//! The decision how a document is described, before anything is stored.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::compression::breaks::Breaks;
use crate::compression::preflate;
use crate::compression::zlib::crc32_of;
use crate::debug;
use crate::document::clean::archive::{Item, assign_paths, locate, read_entries, unpack};
use crate::document::clean::profile::choose_profile;
use crate::document::clean::tiers::{Residual, deduce_models, preflate_corrections, residuals};
use crate::document::zip_writer::{Content, dir_data};
use crate::document::{layout_patch, part_paths, zip_writer};
use crate::info;
use crate::num::to_u64;
use crate::pointer::{Entry, MainProfile, Recipe};
use crate::text;
use crate::util::{self, Error, Result};

/// What the writer is handed for an entry: its data as it stands in the zip.
fn original_content<'doc>(item: &Item<'doc>) -> Content<'doc> {
    if item.entry.is_dir {
        return Content::unchecked(dir_data(item.entry.lfh.method));
    }
    match &item.data {
        None => Content::unchecked(item.comp),
        Some(bytes) => {
            Content { packed: Cow::Borrowed(item.comp), crc: crc32_of(bytes), unpacked: to_u64(bytes.len()) }
        }
    }
}

/// The patch that turns the archive as we write it into the original, or
/// None when they are the same.
#[expect(clippy::indexing_slicing, reason = "The writer asks for the entries it was given, one per item")]
fn layout(buf: &[u8], items: &[Item], comment: &[u8]) -> Result<Option<Vec<u8>>> {
    let entries: Vec<Entry> = items.iter().map(|item| item.entry.clone()).collect();
    let written = zip_writer::write_archive(&entries, &mut |n, _| Ok(original_content(&items[n])), comment)?;
    if written.bytes == buf {
        return Ok(None);
    }
    let regions: Vec<Range<usize>> = items.iter().map(|item| item.region.clone()).collect();
    let patch = layout_patch::make_layout(buf, &regions, &written)?;
    if layout_patch::apply_layout(&written, &patch)? != buf {
        return Err(Error::new("the layout patch does not rebuild it".into()));
    }
    Ok(Some(patch))
}

/// How a document will be stored.
pub enum Plan<'doc> {
    /// Whole, because it cannot be described as a zip; the text says why.
    Whole(String),
    /// Unpacked, with all that is needed to rebuild it.
    Unpacked(Box<UnpackedPlan<'doc>>),
}

/// What is stored for an unpacked document.
pub struct UnpackedPlan<'doc> {
    /// the zip's entries, each with the recipe that rebuilds it
    pub items: Vec<Item<'doc>>,
    /// the pointer's PROFILE line
    pub profile: MainProfile,
    /// the pointer's FALLBACK line, when an entry has corrections
    pub fallback: Option<String>,
    /// what is stored for the entries nothing reproduces exactly, by entry number
    pub residuals: BTreeMap<usize, Residual>,
    /// the patch for the bytes around the entries, when they are not the usual ones
    pub layout: Option<Vec<u8>>,
    /// the archive's comment
    pub comment: &'doc [u8],
    /// path in the parts tree and entry number of each unpacked part
    pub parts: Vec<(String, usize)>,
    /// the zip's own folder entries
    pub dirs: Vec<String>,
}

/// Goes through the tiers and decides how each entry of the document is described.
pub fn plan_document(buf: &[u8]) -> Result<Plan<'_>> {
    util::debug_fail("plan")?;
    let read = locate(buf).and_then(|end| {
        let mut items = read_entries(buf, &end)?;
        unpack(&mut items);
        Ok((items, end.comment))
    });
    let (mut items, comment) = match read {
        Ok(result) => result,
        Err(err) => return Ok(Plan::Whole(format!("it is not a zip this extension can read ({err})"))),
    };
    if items.is_empty() {
        return Ok(Plan::Whole("it has no zip entries".into()));
    }
    let parts = assign_paths(&mut items);
    let dirs: Vec<String> = items
        .iter()
        .filter(|item| item.entry.is_dir && part_paths::safe_name(&item.entry.name))
        .map(|item| text::rstrip(&item.entry.name, "/").to_owned())
        .collect();
    let layout_patch = layout(buf, &items, comment)?;

    let choice = choose_profile(&items)?;
    let profile = choice.main.map_or(MainProfile::Fallback, |main| MainProfile::Known(*main));
    if let Some(main) = choice.main {
        info!("Recording compression profile: {main}");
    }
    let mut recipes: BTreeMap<usize, Recipe> = choice
        .fits
        .into_iter()
        .map(|(i, fit)| {
            let own = (MainProfile::Known(*fit.profile) != profile).then_some(*fit.profile);
            (i, Recipe::Profile { own, breaks: fit.breaks })
        })
        .collect();
    let mut unexplained: Vec<(usize, String)> = Vec::new();
    let mut rest: BTreeSet<usize> = BTreeSet::new();
    for (i, item) in items.iter().enumerate().filter(|(_, item)| item.deflated()) {
        if item.comp.is_empty() {
            unexplained.push((i, "it has no deflate data".to_owned()));
            continue;
        }
        if !recipes.contains_key(&i) {
            rest.insert(i);
        }
    }
    let deduced = deduce_models(&items, &rest)?;
    rest.retain(|i| !deduced.exact.contains_key(i));
    recipes.extend(deduced.exact.into_iter().map(|(i, model)| (i, Recipe::Model { model, residual: false })));
    let mut fallback = None;
    if !rest.is_empty() {
        let made = preflate_corrections(&items, &rest);
        fallback = (!made.corrections.is_empty()).then(preflate::version);
        recipes.extend(made.corrections.into_iter().map(|(i, bytes)| (i, Recipe::Preflate(bytes))));
        unexplained.extend(made.failed);
    }
    let residuals = residuals(&items, &unexplained, &deduced.nearest)?;
    recipes
        .extend(residuals.iter().map(|(&i, found)| (i, Recipe::Model { model: found.model.clone(), residual: true })));
    for (i, item) in items.iter_mut().enumerate() {
        item.entry.recipe = if item.opaque.is_some() { Recipe::Opaque } else { recipes.remove(&i).unwrap_or_default() };
        log_entry(item);
    }
    Ok(Plan::Unpacked(Box::new(UnpackedPlan {
        items,
        profile,
        fallback,
        residuals,
        layout: layout_patch,
        comment,
        parts,
        dirs,
    })))
}

/// One line in the log for an entry and what was decided about it.
fn log_entry(item: &Item) {
    let entry = &item.entry;
    let recipe = match &entry.recipe {
        Recipe::Profile { own, breaks } => {
            let offsets = match breaks {
                Breaks::None => "none".to_owned(),
                Breaks::FullFlushes(at) => format!("full:{at:?}"),
                Breaks::BlockEnds(at) => format!("block:{at:?}"),
            };
            format!("profile={} breaks={offsets}", own.map_or("-".to_owned(), |profile| profile.to_string()))
        }
        Recipe::Model { model, residual } => format!("deflate={} residual={residual}", model.settings),
        Recipe::Preflate(corrections) => format!("preflate={} bytes", corrections.len()),
        Recipe::Opaque => "opaque".to_owned(),
    };
    debug!(
        "entry {}: method={} dir={} comp={} uncomp={} {recipe}",
        text::quoted(&entry.name),
        entry.lfh.method,
        entry.is_dir,
        item.comp.len(),
        item.unpacked
    );
}
