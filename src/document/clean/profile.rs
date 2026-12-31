//! The first tier: a listed profile that writes the same bytes.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ptr;

use crate::compression::blocks::{BlockEnds, EmptyBlocks};
use crate::compression::breaks::Breaks;
use crate::compression::fit::fit_breaks;
use crate::compression::profiles::{self, Flush, Profile, Shape};
use crate::document::clean::archive::Item;
use crate::util::Result;
use crate::{debug, info, warning};

/// Profiles whose block breaks are searched for one entry; each search costs many compressions.
const FIT_ATTEMPTS: usize = 3;

/// The shape of a stream with these empty blocks.
fn stream_shape(comp: &[u8], empty: &EmptyBlocks) -> Shape {
    if !empty.any {
        return Shape::Plain;
    }
    if empty.inside.is_empty() && comp.ends_with(profiles::SYNC_TAIL) {
        return Shape::Tail;
    }
    Shape::Flushes
}

/// A deflated entry while a profile is searched for it.
struct Stream<'items, 'doc> {
    /// the entry's number
    index: usize,
    /// the entry itself
    item: &'items Item<'doc>,
    /// offsets of the empty blocks before its end
    flushes: Vec<u64>,
    /// which profiles can have written it at all
    shape: Shape,
}

/// The entries that have deflate data, largest first.
fn deflated_streams<'items, 'doc>(items: &'items [Item<'doc>]) -> Vec<Stream<'items, 'doc>> {
    let mut deflated: Vec<(usize, &Item)> =
        items.iter().enumerate().filter(|(_, item)| item.deflated() && !item.comp.is_empty()).collect();
    deflated.sort_by_key(|(_, item)| Reverse(item.comp.len()));
    deflated
        .into_iter()
        .map(|(index, item)| {
            let scanned = BlockEnds::scan(item.comp, item.unpacked).map(|blocks| blocks.repeated());
            let empty = scanned.unwrap_or_else(|err| {
                warning!("block scan failed for {}: {}", item.entry.name, err);
                EmptyBlocks::default()
            });
            Stream { index, item, shape: stream_shape(item.comp, &empty), flushes: empty.inside }
        })
        .collect()
}

/// What `profile` needs to reproduce the entry, or None when it cannot.
/// `allow_fit`: also search for block breaks, which costs many compressions.
fn fit_entry(stream: &Stream, profile: &Profile, allow_fit: bool) -> Result<Option<Breaks>> {
    let (raw, comp, flushes) = (stream.item.raw(), stream.item.comp, &stream.flushes);
    if profile.flush == Flush::Full {
        let breaks = Breaks::full_flushes(flushes.clone());
        return Ok(profiles::entry_matches(raw, comp, profile, &breaks)?.then_some(breaks));
    }
    if profiles::entry_matches(raw, comp, profile, &Breaks::None)? {
        return Ok(Some(Breaks::None));
    }
    if !(allow_fit && profiles::fittable(profile)) {
        return Ok(None);
    }
    Ok(fit_breaks(raw, comp, &profile.settings)?.map(Breaks::block_ends))
}

/// A profile that reproduces an entry.
pub struct Fit {
    /// the profile
    pub profile: &'static Profile,
    /// where its compressor was interrupted
    pub breaks: Breaks,
}

/// The profiles of a document's entries.
#[derive(Default)]
pub struct Choice {
    /// the one most of them use; None when no entry has one
    pub main: Option<&'static Profile>,
    /// what reproduces each entry, by entry number
    pub fits: BTreeMap<usize, Fit>,
}

/// The profiles by how much of the entry each reproduces, most first; ties keep their order.
fn ranked(candidates: Vec<&'static Profile>, stream: &Stream) -> Result<Vec<&'static Profile>> {
    let mut scored = Vec::with_capacity(candidates.len());
    for profile in candidates {
        scored.push((Reverse(profiles::matching_prefix(stream.item.raw(), stream.item.comp, profile)?), profile));
    }
    scored.sort_by_key(|(prefix, _)| *prefix);
    Ok(scored.into_iter().map(|(_, profile)| profile).collect())
}

/// Whether `list` has this very entry of the profile table.
fn lists(list: &[&'static Profile], profile: &'static Profile) -> bool {
    list.iter().any(|other| ptr::eq(*other, profile))
}

/// The profile for every deflated entry that has one.
pub fn choose_profile(items: &[Item]) -> Result<Choice> {
    let streams = deflated_streams(items);
    let Some(largest) = streams.first() else {
        return Ok(Choice { main: profiles::table().first(), fits: BTreeMap::new() });
    };
    match one_profile_for_all(&streams, largest)? {
        Some(choice) => Ok(choice),
        None => profile_per_entry(&streams),
    }
}

/// The first profile that reproduces every entry, if there is one.
fn one_profile_for_all(streams: &[Stream], largest: &Stream) -> Result<Option<Choice>> {
    let all = |shape: Shape| streams.iter().all(|stream| stream.shape == shape);
    let accepting = |shape: Shape| -> Vec<&'static Profile> {
        profiles::table()
            .iter()
            .filter(|profile| profile.flush != Flush::Full && profiles::accepts(profile, shape))
            .collect()
    };
    let mut candidates: Vec<&'static Profile> = Vec::new();
    if streams.iter().all(|stream| stream.shape != Shape::Plain) {
        candidates.extend(profiles::table().iter().filter(|profile| profile.flush == Flush::Full));
    }
    for shape in [Shape::Tail, Shape::Plain] {
        if all(shape) {
            candidates.extend(ranked(accepting(shape), largest)?);
        }
    }
    'candidates: for profile in candidates {
        let mut fits = BTreeMap::new();
        for stream in streams {
            if let Some(breaks) = fit_entry(stream, profile, true)? {
                fits.insert(stream.index, Fit { profile, breaks });
            } else {
                debug!("Profile {} rejected", profile.name);
                continue 'candidates;
            }
        }
        info!("Profile {} reproduces every deflated entry", profile.name);
        return Ok(Some(Choice { main: Some(profile), fits }));
    }
    Ok(None)
}

/// A profile for each entry that has one, and the one most of them use.
fn profile_per_entry(streams: &[Stream]) -> Result<Choice> {
    let mut used: Vec<&'static Profile> = Vec::new();
    let mut fits: BTreeMap<usize, Fit> = BTreeMap::new();
    for stream in streams {
        let Some(fit) = find_profile(stream, &used)? else {
            info!("No profile reproduces {}", stream.item.entry.name);
            continue;
        };
        if !lists(&used, fit.profile) {
            used.push(fit.profile);
        }
        fits.insert(stream.index, fit);
    }
    let counts: Vec<(&'static Profile, usize)> = used
        .iter()
        .map(|&profile| (profile, fits.values().filter(|fit| ptr::eq(fit.profile, profile)).count()))
        .collect();
    // of several with the same count the one found first; `max_by_key` takes the last
    let Some((main, _)) = counts.iter().rev().max_by_key(|(_, count)| *count) else {
        warning!("No profile reproduces any entry; the pointer records PROFILE fallback");
        return Ok(Choice::default());
    };
    info!(
        "Profiles per entry: {}; {} for the fallback",
        counts.iter().map(|(profile, count)| format!("{profile} x{count}")).collect::<Vec<_>>().join(", "),
        streams.len() - fits.len()
    );
    Ok(Choice { main: Some(main), fits })
}

/// The profile for one entry: those `used` by earlier entries first, then the
/// rest of the table, and only then the closest ones with block breaks.
fn find_profile(stream: &Stream, used: &[&'static Profile]) -> Result<Option<Fit>> {
    let allowed: Vec<&'static Profile> =
        profiles::table().iter().filter(|profile| profiles::accepts(profile, stream.shape)).collect();
    let mut order: Vec<&'static Profile> = used.iter().copied().filter(|profile| lists(&allowed, profile)).collect();
    order.extend(allowed.iter().copied().filter(|profile| !lists(used, profile)));
    for profile in order {
        if let Some(breaks) = fit_entry(stream, profile, false)? {
            return Ok(Some(Fit { profile, breaks }));
        }
    }
    let mut fits: Vec<&'static Profile> =
        used.iter().copied().filter(|profile| lists(&allowed, profile) && profiles::fittable(profile)).collect();
    let fittable: Vec<_> = allowed.iter().copied().filter(|profile| profiles::fittable(profile)).collect();
    for profile in ranked(fittable, stream)? {
        if !lists(&fits, profile) {
            fits.push(profile);
        }
    }
    for profile in fits.into_iter().take(FIT_ATTEMPTS) {
        if let Some(breaks) = fit_entry(stream, profile, true)? {
            return Ok(Some(Fit { profile, breaks }));
        }
    }
    Ok(None)
}
