//! The tiers for what no profile reproduces: a deduced model, preflate's
//! corrections, and the closest model with a patch.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;

use crate::compression::deduce::{self, Model, Params};
use crate::compression::zlib::Engine;
use crate::compression::{othermethods, patch, preflate};
use crate::document::cache;
use crate::document::clean::archive::Item;
use crate::num::to_u64;
use crate::util::{self, Error, Result};
use crate::{debug, info, warning};

/// "0" turns off the search for a compressor model.
pub const DEDUCE_ENV: &str = "ZIPPY_DEDUCE";

/// The entries with these numbers, in archive order.
fn chosen<'items, 'doc>(items: &'items [Item<'doc>], wanted: &BTreeSet<usize>) -> Vec<(usize, &'items Item<'doc>)> {
    items.iter().enumerate().filter(|(i, _)| wanted.contains(i)).collect()
}

/// Corrections per entry, entries it failed on and why.
type Corrections = (BTreeMap<usize, Vec<u8>>, Vec<(usize, String)>);

/// The preflate tier for these deflated entries.
pub fn preflate_corrections(items: &[Item], deflated: &BTreeSet<usize>) -> Corrections {
    let entries = chosen(items, deflated);
    let streams: Vec<&[u8]> = entries.iter().map(|(_, it)| it.comp).collect();
    let results = preflate::split(&streams);
    let mut corrections = BTreeMap::new();
    let mut failed = Vec::new();
    for ((i, it), result) in entries.into_iter().zip(results) {
        match result {
            Ok(bytes) => {
                corrections.insert(i, bytes);
            }
            Err(why) => {
                warning!("preflate cannot model {}: {}", it.name, why);
                failed.push((i, format!("preflate cannot model it: {why}")));
            }
        }
    }
    info!(
        "Fallback {}: {} of {} deflated entries, {} bytes of corrections",
        preflate::version(),
        corrections.len(),
        deflated.len(),
        corrections.values().map(Vec::len).sum::<usize>()
    );
    (corrections, failed)
}

/// The exact model per entry, and the closest ones for the entries without.
type Deductions = (BTreeMap<usize, Model>, HashMap<usize, Vec<Model>>);

/// deduce for the entries no profile reproduces, largest first, hints first.
pub fn deduce_models(items: &[Item], todo: &BTreeSet<usize>) -> Result<Deductions> {
    let mut found = BTreeMap::new();
    let mut closest = HashMap::new();
    let mut hints: Vec<Model> = Vec::new();
    if env::var(DEDUCE_ENV).is_ok_and(|value| value == "0") {
        return Ok((found, closest));
    }
    let mut order = chosen(items, todo);
    order.sort_by_key(|(_, it)| Reverse(it.comp.len()));
    let mut left = util::max_search();
    for (i, it) in order {
        let size = to_u64(it.raw().len());
        if size > left {
            info!(
                "{} is not searched for its compressor: the document's parts are past {} MiB ({})",
                it.name,
                util::max_search() >> 20,
                util::MAX_SEARCH_ENV
            );
            continue;
        }
        left -= size;
        let key = cache::key(it.comp, &hints);
        let cached = key.as_deref().and_then(|text| cache::get(text, it.raw(), it.comp));
        let deduced = if let Some(deduced) = cached {
            debug!("deduce cache hit for {}", it.name);
            deduced
        } else {
            let searched = deduce::deduce(it.raw(), it.comp, &hints)?;
            if let Some(text) = &key {
                cache::put(text, &searched);
            }
            searched
        };
        if let Some(model) = deduced.model {
            let bare = Model::bare(model.params);
            if hints.len() < util::MAX_HINTS && !hints.contains(&bare) {
                hints.push(bare);
            }
            info!(
                "Deduced {}: deflate={} events={} ({} tried)",
                it.name,
                model.params_text(),
                if model.events.is_empty() { "-".to_owned() } else { model.events_text() },
                deduced.tried
            );
            found.insert(i, model);
        } else {
            info!("No compressor model reproduces {} ({} tried)", it.name, deduced.tried);
            closest.insert(i, deduced.nearest);
        }
    }
    Ok((found, closest))
}

/// What a residual is the difference to: the output of the closest compressor.
#[derive(Clone)]
pub enum ResModel {
    /// A deflate compressor with its settings and flushes.
    Deflate(Model),
    /// A bzip2 or LZMA compressor, as pointer text.
    Codec(String),
}

/// Closest model, the patch from its output, and why the entry needs one.
pub type Residual = (ResModel, Vec<u8>, String);

/// The last tier: for each entry in `todo` the closest compressor and a patch
/// from what it writes to the entry's real data, tried out before it is used.
#[expect(clippy::indexing_slicing, reason = "The numbers in `todo` were counted from `items`")]
#[expect(clippy::expect_used, reason = "`best_residual` always tries the model that only stores")]
pub fn residuals(
    items: &[Item],
    todo: &[(usize, String)],
    models: &HashMap<usize, Vec<Model>>,
    codecs: &BTreeMap<usize, Vec<String>>,
) -> Result<BTreeMap<usize, Residual>> {
    let mut out = BTreeMap::new();
    for (number, why) in todo {
        let i = *number;
        let it = &items[i];
        let (data, comp) = (it.raw(), it.comp);
        let (model, patch, have) = if othermethods::is_other(it.method) {
            let mut best: Option<(String, Vec<u8>)> = None;
            for codec in &codecs[&i] {
                let patch = patch::make_patch(&othermethods::compress(codec, data)?, comp);
                if best.as_ref().is_none_or(|current| patch.len() < current.1.len()) {
                    best = Some((codec.clone(), patch));
                }
            }
            let (codec, patch) = best.ok_or_else(|| Error(format!("no codec model for {}", it.name)))?;
            let have = othermethods::compress(&codec, data)?;
            (ResModel::Codec(codec), patch, have)
        } else {
            let default = [Model::bare(Params { engine: Engine::Zlib, level: 6, memlevel: 8, wbits: 15, strategy: 0 })];
            let near = models.get(&i).filter(|list| !list.is_empty()).map_or(&default[..], Vec::as_slice);
            let (model, patch) = deduce::best_residual(data, comp, near)?.expect("at least one model is tried");
            let have = deduce::compress(data, &model)?;
            (ResModel::Deflate(model), patch, have)
        };
        if patch::apply_patch(&have, &patch)? != comp {
            return Err(Error(format!("residual for {} does not rebuild it", it.name)));
        }
        out.insert(i, (model, patch, why.clone()));
    }
    Ok(out)
}

/// The exact codec per entry, and the closest ones for the entries without.
type CodecModels = (BTreeMap<usize, String>, BTreeMap<usize, Vec<String>>);

/// bzip2 and LZMA entries.
pub fn codec_models(items: &[Item]) -> Result<CodecModels> {
    let mut found = BTreeMap::new();
    let mut closest = BTreeMap::new();
    let mut left = util::MAX_CODEC_SEARCH_DOC;
    for (i, it) in items.iter().enumerate() {
        if it.is_dir || it.opaque.is_some() || !othermethods::is_other(it.method) {
            continue;
        }
        if to_u64(it.raw().len()) > left {
            // the document's search budget is spent: no search, a residual
            // against the first candidate
            closest.insert(i, othermethods::candidates(it.method, it.comp)?.into_iter().take(1).collect());
            continue;
        }
        left = left.saturating_sub(to_u64(it.raw().len()));
        let (exact, near) = othermethods::deduce(it.method, it.raw(), it.comp)?;
        match exact {
            Some(codec) => {
                found.insert(i, codec);
            }
            None => {
                closest.insert(i, near);
            }
        }
    }
    Ok((found, closest))
}
