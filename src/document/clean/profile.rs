//! The first tier: a listed profile that writes the same bytes.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ptr;

use crate::compression::breaks;
use crate::compression::profiles::{self, Flush, Profile, Shape};
use crate::document::clean::archive::Item;
use crate::document::pointer::{BREAK_BLOCK, BREAK_FULL, BREAK_NONE};
use crate::util::Result;
use crate::{debug, info, warning};

/// Profiles whose block breaks are searched for one entry; each search costs many compressions.
const FIT_ATTEMPTS: usize = 3;

/// The shape of a stream, from whether it has empty blocks and where those before its end are.
fn stream_shape(comp: &[u8], empty: bool, flushes: &[u64]) -> Shape {
    if !empty {
        return Shape::Plain;
    }
    if flushes.is_empty() && comp.ends_with(profiles::SYNC_TAIL) {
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
        items.iter().enumerate().filter(|(_, it)| it.deflated() && !it.comp.is_empty()).collect();
    deflated.sort_by_key(|(_, it)| Reverse(it.comp.len()));
    deflated
        .into_iter()
        .map(|(index, item)| {
            let (empty, flushes) = match breaks::empty_blocks(item.comp, item.usize_) {
                Ok(blocks) => blocks,
                Err(err) => {
                    warning!("block scan failed for {}: {}", item.name, err);
                    (false, Vec::new())
                }
            };
            Stream { index, item, shape: stream_shape(item.comp, empty, &flushes), flushes }
        })
        .collect()
}

/// The kind of the breaks a profile needs to reproduce an entry, and their offsets.
type Fit = (u8, Vec<u64>);

/// What `profile` needs to reproduce the entry, or None when it cannot.
/// `allow_fit`: also search for block breaks, which costs many compressions.
fn fit_entry(stream: &Stream, profile: &Profile, allow_fit: bool) -> Result<Option<Fit>> {
    let (raw, comp, flushes) = (stream.item.raw(), stream.item.comp, &stream.flushes);
    if profile.flush == Flush::Full {
        let kind = if flushes.is_empty() { BREAK_NONE } else { BREAK_FULL };
        if profiles::entry_matches(raw, comp, profile, kind, flushes)? {
            return Ok(Some((kind, flushes.clone())));
        }
        return Ok(None);
    }
    if profiles::entry_matches(raw, comp, profile, BREAK_NONE, &[])? {
        return Ok(Some((BREAK_NONE, Vec::new())));
    }
    if !(allow_fit && profiles::fittable(profile)) {
        return Ok(None);
    }
    Ok(breaks::fit_breaks(raw, comp, stream.item.usize_, profile.level, profile.memlevel, profile.strategy)?
        .map(|offsets| (BREAK_BLOCK, offsets)))
}

/// Per entry number: the profile that reproduces it, as pointer text, with the kind and offsets of its breaks.
pub type Assign = BTreeMap<usize, (&'static str, u8, Vec<u64>)>;

/// The profiles by how much of the entry each reproduces, most first; ties keep their order.
fn ranked(profs: Vec<&'static Profile>, stream: &Stream) -> Result<Vec<&'static Profile>> {
    let mut scored = Vec::with_capacity(profs.len());
    for profile in profs {
        scored.push((Reverse(profiles::matching_prefix(stream.item.raw(), stream.item.comp, profile)?), profile));
    }
    scored.sort_by_key(|(prefix, _)| *prefix);
    Ok(scored.into_iter().map(|(_, profile)| profile).collect())
}

/// Whether `list` has this very entry of the profile table.
fn lists(list: &[&'static Profile], profile: &'static Profile) -> bool {
    list.iter().any(|other| ptr::eq(*other, profile))
}

/// The profile for every deflated entry, and the one most of them use (None: no entry has one).
pub fn choose_profile(items: &[Item]) -> Result<(Option<&'static str>, Assign)> {
    let streams = deflated_streams(items);
    let Some(largest) = streams.first() else {
        return Ok((profiles::table().first().map(|profile| profile.listed_spec), Assign::new()));
    };
    if let Some((profile, assign)) = one_profile_for_all(&streams, largest)? {
        return Ok((Some(profile), assign));
    }
    profile_per_entry(&streams)
}

/// The first profile that reproduces every entry, if there is one.
fn one_profile_for_all(streams: &[Stream], largest: &Stream) -> Result<Option<(&'static str, Assign)>> {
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
        let mut assign = Assign::new();
        for stream in streams {
            if let Some((kind, offsets)) = fit_entry(stream, profile, true)? {
                assign.insert(stream.index, (profile.listed_spec, kind, offsets));
            } else {
                debug!("Profile {} rejected", profile.name);
                continue 'candidates;
            }
        }
        info!("Profile {} reproduces every deflated entry", profile.name);
        return Ok(Some((profile.listed_spec, assign)));
    }
    Ok(None)
}

/// A profile for each entry that has one, and the one most of them use.
fn profile_per_entry(streams: &[Stream]) -> Result<(Option<&'static str>, Assign)> {
    let mut used: Vec<&'static Profile> = Vec::new();
    let mut assign = Assign::new();
    for stream in streams {
        let Some((profile, (kind, offsets))) = find_profile(stream, &used)? else {
            info!("No profile reproduces {}", stream.item.name);
            continue;
        };
        if !lists(&used, profile) {
            used.push(profile);
        }
        assign.insert(stream.index, (profile.listed_spec, kind, offsets));
    }
    let counts: Vec<(&'static str, usize)> = used
        .iter()
        .map(|profile| {
            let count = assign.values().filter(|(name, _, _)| *name == profile.listed_spec).count();
            (profile.listed_spec, count)
        })
        .collect();
    // of several with the same count the one found first; `max_by_key` takes the last
    let Some((default, _)) = counts.iter().rev().max_by_key(|(_, count)| *count) else {
        warning!("No profile reproduces any entry; the pointer records PROFILE fallback");
        return Ok((None, assign));
    };
    info!(
        "Profiles per entry: {}; {} for the fallback",
        counts.iter().map(|(n, count)| format!("{n} x{count}")).collect::<Vec<_>>().join(", "),
        streams.len() - assign.len()
    );
    Ok((Some(*default), assign))
}

/// The profile for one entry: those `used` by earlier entries first, then the
/// rest of the table, and only then the closest ones with block breaks.
fn find_profile(stream: &Stream, used: &[&'static Profile]) -> Result<Option<(&'static Profile, Fit)>> {
    let allowed: Vec<&'static Profile> =
        profiles::table().iter().filter(|profile| profiles::accepts(profile, stream.shape)).collect();
    let mut order: Vec<&'static Profile> = used.iter().copied().filter(|profile| lists(&allowed, profile)).collect();
    order.extend(allowed.iter().copied().filter(|profile| !lists(used, profile)));
    for profile in order {
        if let Some(fit) = fit_entry(stream, profile, false)? {
            return Ok(Some((profile, fit)));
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
        if let Some(fit) = fit_entry(stream, profile, true)? {
            return Ok(Some((profile, fit)));
        }
    }
    Ok(None)
}
