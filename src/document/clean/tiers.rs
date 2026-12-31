//! The tiers for what no profile reproduces: a deduced model, preflate's
//! corrections, and the closest model with a patch.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::compression::deduce::{self, Model, Params};
use crate::compression::zlib::Engine;
use crate::compression::{patch, preflate};
use crate::document::clean::archive::Item;
use crate::limits;
use crate::num::to_u64;
use crate::util::{Error, Result};
use crate::{info, warning};

/// The entries with these numbers, in archive order.
fn chosen<'items, 'doc>(items: &'items [Item<'doc>], wanted: &BTreeSet<usize>) -> Vec<(usize, &'items Item<'doc>)> {
    items.iter().enumerate().filter(|(i, _)| wanted.contains(i)).collect()
}

/// Corrections per entry, entries it failed on and why.
type Corrections = (BTreeMap<usize, Vec<u8>>, Vec<(usize, String)>);

/// The preflate tier for these deflated entries.
pub fn preflate_corrections(items: &[Item], deflated: &BTreeSet<usize>) -> Corrections {
    let entries = chosen(items, deflated);
    let streams: Vec<&[u8]> = entries.iter().map(|(_, item)| item.comp).collect();
    let results = preflate::split(&streams);
    let mut corrections = BTreeMap::new();
    let mut failed = Vec::new();
    for ((i, item), result) in entries.into_iter().zip(results) {
        match result {
            Ok(bytes) => {
                corrections.insert(i, bytes);
            }
            Err(why) => {
                warning!("preflate cannot model {}: {}", item.name, why);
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
    let mut order = chosen(items, todo);
    order.sort_by_key(|(_, item)| Reverse(item.comp.len()));
    let mut left = limits::max_search();
    for (i, item) in order {
        let size = to_u64(item.raw().len());
        if size > left {
            info!(
                "{} is not searched for its compressor: the document's parts are past {} MiB",
                item.name,
                limits::max_search() >> 20
            );
            continue;
        }
        left -= size;
        let deduced = deduce::deduce(item.raw(), item.comp, &hints)?;
        if let Some(model) = deduced.model {
            let bare = Model::bare(model.params);
            if hints.len() < limits::MAX_HINTS && !hints.contains(&bare) {
                hints.push(bare);
            }
            info!(
                "Deduced {}: deflate={} events={} ({} tried)",
                item.name,
                model.params_text(),
                if model.events.is_empty() { "-".to_owned() } else { model.events_text() },
                deduced.tried
            );
            found.insert(i, model);
        } else {
            info!("No compressor model reproduces {} ({} tried)", item.name, deduced.tried);
            closest.insert(i, deduced.nearest);
        }
    }
    Ok((found, closest))
}

/// Closest model, the patch from its output, and why the entry needs one.
pub type Residual = (Model, Vec<u8>, String);

/// The last tier: for each entry in `todo` the closest compressor and a patch
/// from what it writes to the entry's real data, tried out before it is used.
#[expect(clippy::indexing_slicing, reason = "The numbers in `todo` were counted from `items`")]
#[expect(clippy::expect_used, reason = "`best_residual` always tries the model that only stores")]
pub fn residuals(
    items: &[Item],
    todo: &[(usize, String)],
    models: &HashMap<usize, Vec<Model>>,
) -> Result<BTreeMap<usize, Residual>> {
    let mut out = BTreeMap::new();
    for (number, why) in todo {
        let i = *number;
        let item = &items[i];
        let (data, comp) = (item.raw(), item.comp);
        let default = [Model::bare(Params { engine: Engine::Zlib, level: 6, memlevel: 8, wbits: 15, strategy: 0 })];
        let near = models.get(&i).filter(|list| !list.is_empty()).map_or(&default[..], Vec::as_slice);
        let (model, patch) = deduce::best_residual(data, comp, near)?.expect("at least one model is tried");
        let have = deduce::compress(data, &model)?;
        if patch::apply_patch(&have, &patch)? != comp {
            return Err(Error(format!("residual for {} does not rebuild it", item.name)));
        }
        out.insert(i, (model, patch, why.clone()));
    }
    Ok(out)
}
