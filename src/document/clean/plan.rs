//! The decision how a document is described, before anything is stored.

use std::borrow::{Cow, ToOwned};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::compression::deduce::Model;
use crate::compression::preflate;
use crate::compression::zlib::crc32_of;
use crate::document::clean::archive::{Item, assign_paths, locate, read_entries, unpack};
use crate::document::clean::profile::{Assign, choose_profile};
use crate::document::clean::tiers::{ResModel, Residual, codec_models, deduce_models, preflate_corrections, residuals};
use crate::document::pointer::{self, BREAK_FULL, BREAK_NONE, Entry, Policy};
use crate::document::ziplayout;
use crate::num::to_u64;
use crate::util::{self, Error, Result};
use crate::{debug, info};

/// What the writer is handed for entry n.
pub fn writer_part<'doc>(entry: &Entry, comp: &'doc [u8], data: Option<&[u8]>) -> ziplayout::Part<'doc> {
    if entry.is_dir {
        return (Cow::Borrowed(ziplayout::dir_data(entry.lfh.method)), 0, 0);
    }
    match data {
        None => (Cow::Borrowed(comp), 0, 0),
        Some(bytes) => (Cow::Borrowed(comp), crc32_of(bytes), to_u64(bytes.len())),
    }
}

/// The patch that turns the archive as we write it into the original, or
/// None when they are the same.
#[expect(clippy::indexing_slicing, reason = "The writer asks for the entries it was given, one per item")]
fn layout(buf: &[u8], items: &[Item], comment: &[u8]) -> Result<Option<Vec<u8>>> {
    let entries: Vec<Entry> = items.iter().map(|it| it.entry.clone()).collect();
    let mut regions = Vec::new();
    let rebuilt = ziplayout::write_archive(
        &entries,
        &mut |n, entry| Ok(writer_part(entry, items[n].comp, items[n].data.as_deref())),
        comment,
        Some(&mut regions),
    )?;
    if rebuilt == buf {
        return Ok(None);
    }
    let orig: Vec<(usize, usize)> = items.iter().map(|it| it.region).collect();
    let patch = ziplayout::make_layout(buf, &orig, &rebuilt, &regions)?;
    if ziplayout::apply_layout(&rebuilt, &regions, &patch)? != buf {
        return Err(Error("the layout patch does not rebuild it".into()));
    }
    Ok(Some(patch))
}

/// How a document will be stored.
pub enum Plan<'doc> {
    /// Whole, because it cannot be described as a zip.
    Original {
        /// why, for the user
        reason: String,
        /// files to store next to it, by path
        parts: Vec<(String, Cow<'doc, [u8]>)>,
        /// folders to store next to it
        dirs: Vec<String>,
    },
    /// Unpacked, with all that is needed to rebuild it.
    Pointer(Box<PointerPlan<'doc>>),
}

/// What is stored for an unpacked document. The maps go by entry number.
pub struct PointerPlan<'doc> {
    /// the zip's entries
    pub items: Vec<Item<'doc>>,
    /// the pointer's PROFILE line
    pub profile: String,
    /// the profile and breaks of the entries that a profile reproduces
    pub assign: Assign,
    /// the pointer's FALLBACK line, when an entry has corrections
    pub fallback: Option<String>,
    /// preflate's corrections
    pub corrections: BTreeMap<usize, Vec<u8>>,
    /// the deduced compressors
    pub models: BTreeMap<usize, Model>,
    /// what is stored for the entries nothing reproduces exactly
    pub residual: BTreeMap<usize, Residual>,
    /// the settings of the bzip2 and LZMA entries
    pub codecs: BTreeMap<usize, String>,
    /// the patch for the bytes around the entries, when they are not the usual ones
    pub layout: Option<Vec<u8>>,
    /// the archive's comment
    pub comment: Vec<u8>,
    /// path in the parts tree and entry number of each unpacked part
    pub parts: Vec<(String, usize)>,
    /// the zip's own folder entries
    pub dirs: Vec<String>,
}

/// Goes through the tiers and decides how each entry of the document is described.
pub fn plan_document(buf: &[u8]) -> Result<Plan<'_>> {
    util::debug_fail("plan")?;
    let read = locate(buf).and_then(|(cd_off, cd_size, comment, base)| {
        let mut items = read_entries(buf, cd_off, cd_size, base)?;
        unpack(&mut items);
        Ok((items, comment))
    });
    let (mut items, comment) = match read {
        Ok(result) => result,
        Err(err) => {
            return Ok(Plan::Original {
                reason: format!("it is not a zip this extension can read ({err})"),
                parts: Vec::new(),
                dirs: Vec::new(),
            });
        }
    };
    if items.is_empty() {
        return Ok(Plan::Original { reason: "it has no zip entries".into(), parts: Vec::new(), dirs: Vec::new() });
    }
    let parts = assign_paths(&mut items);
    let dirs: Vec<String> = items
        .iter()
        .filter(|it| it.is_dir && ziplayout::safe_name(&it.name))
        .map(|it| util::rstrip(&it.name, "/").to_owned())
        .collect();
    let lay = layout(buf, &items, comment)?;

    let (profile_name, assign) = choose_profile(&items)?;
    let mut unexplained: Vec<(usize, String)> = Vec::new();
    let mut rest: BTreeSet<usize> = BTreeSet::new();
    for (i, it) in items.iter().enumerate().filter(|(_, it)| it.deflated()) {
        if it.comp.is_empty() {
            unexplained.push((i, "it has no deflate data".to_owned()));
            continue;
        }
        if !assign.contains_key(&i) {
            rest.insert(i);
        }
    }
    let mut corrections = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut closest = HashMap::new();
    if !rest.is_empty() {
        let (found, near) = deduce_models(&items, &rest)?;
        for i in found.keys() {
            rest.remove(i);
        }
        models = found;
        closest = near;
    }
    if !rest.is_empty() {
        let (made, failed) = preflate_corrections(&items, &rest);
        corrections = made;
        unexplained.extend(failed);
    }
    let (codecs, codec_closest) = codec_models(&items)?;
    unexplained.extend(codec_closest.keys().map(|&i| (i, "no bzip2/LZMA model reproduces it".into())));
    let residual = residuals(&items, &unexplained, &closest, &codec_closest)?;
    let profile = match profile_name {
        Some(path) => {
            info!("Recording compression profile: {path}");
            path.to_owned()
        }
        None => pointer::FALLBACK_PROFILE.to_owned(),
    };
    let fallback = (!corrections.is_empty()).then(preflate::version);
    Ok(Plan::Pointer(Box::new(PointerPlan {
        items,
        profile,
        assign,
        fallback,
        corrections,
        models,
        residual,
        codecs,
        layout: lay,
        comment: comment.to_vec(),
        parts,
        dirs,
    })))
}

/// The entries as the pointer describes them: each with the tier that rebuilds it.
pub fn pointer_entries(plan: &PointerPlan) -> Vec<Entry> {
    let mut out = Vec::with_capacity(plan.items.len());
    for (i, it) in plan.items.iter().enumerate() {
        let (name, kind, offs) = match plan.assign.get(&i) {
            Some((n, byte, offsets)) => (Some(*n), *byte, offsets.clone()),
            None => (None, BREAK_NONE, Vec::new()),
        };
        let mut entry = it.entry.clone();
        let (mut model, mut codec) = (plan.models.get(&i).cloned(), plan.codecs.get(&i).cloned());
        match plan.residual.get(&i).map(|residual| residual.0.clone()) {
            Some(ResModel::Deflate(found)) => model = Some(found),
            Some(ResModel::Codec(found)) => codec = Some(found),
            None => {}
        }
        entry.policy = Policy {
            use_data_descriptor: entry.policy.use_data_descriptor,
            dd_has_signature: entry.policy.dd_has_signature,
            break_kind: if offs.is_empty() { BREAK_NONE } else { kind },
            flush_offsets: offs.clone(),
            preflate: plan.corrections.get(&i).cloned(),
            profile: name.filter(|n| *n != plan.profile).map(ToOwned::to_owned),
            deflate: model.as_ref().map(Model::params_text),
            events: model.as_ref().map(Model::events_text).unwrap_or_default(),
            residual: plan.residual.contains_key(&i),
            codec,
            part: it.part,
            opaque: it.opaque.is_some(),
        };
        debug!(
            "entry {}: method={} dir={} comp={} uncomp={} profile={} breaks={}:{}",
            pointer::py_repr(&it.name),
            it.method,
            if it.is_dir { "True" } else { "False" },
            it.comp.len(),
            it.usize_,
            name.unwrap_or("-"),
            match kind {
                BREAK_NONE => "none",
                BREAK_FULL => "full",
                _ => "block",
            },
            if offs.is_empty() { "-".to_owned() } else { format!("{offs:?}") }
        );
        out.push(entry);
    }
    out
}
