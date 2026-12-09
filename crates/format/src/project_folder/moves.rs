//! A sequence moved between bins when its two sides are saved separately.
//!
//! Saving the destination gives it the sequence's id, so every timeline that uses the sequence
//! follows the saved cut. The source bin's side isn't saved yet, so its record still lists that
//! id, for the cut as it was. Reading the folder gives that entry an id of its own: a
//! [`BinCopy`] renames the bin's entry, and a [`CopyIdentity`] lets the copy share the payload
//! the cut was stored in. Neither the bin's record nor the old cut is rewritten.
//!
//! Saving the source bin's removal first keeps a [`MoveBackup`] of the cut that left it.
use super::invalid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;

/// The stored entry `original` of bin `bin` reads as the item `copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinCopy {
    pub bin: u64,
    pub original: u64,
    pub copy: u64,
}

/// Where a sequence can be recovered from after it left the bin `source`. The revision that holds
/// this recorded the move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBackup {
    pub source: u64,
    pub destination: u64,
    pub sequence: u64,
    /// The cut as it left: a revision for [`super::rescue`] and [`super::restore_copy`].
    pub snapshot: String,
    /// The revision that last saved it in `source`.
    pub saved_source: String,
}

/// An item that reads the payload stored for the sequence `stored` under its own id and `name`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CopyIdentity {
    pub(super) stored: u64,
    pub(super) name: String,
}

impl CopyIdentity {
    pub(super) fn apply(&self, id: u64, payload: &mut Value) -> io::Result<()> {
        if payload["id"].as_u64() != Some(self.stored) || !payload["kind"]["Sequence"].is_object() {
            return Err(invalid("invalid sequence copy payload"));
        }
        payload["id"] = id.into();
        payload["created"] = id.into();
        payload["name"] = self.name.clone().into();
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Side {
    /// Bin entries as stored, under the moved sequence's id.
    Stored,
    /// Bin entries as read, under the copy's id.
    Read,
}

/// Rename the entries of `bins` that `copies` names to their ids on the other side, `to`.
pub(super) fn rename_entries(bins: &mut BTreeMap<u64, Value>, copies: &[BinCopy], to: Side) -> io::Result<()> {
    // One pass over each bin, however many of its entries are copies.
    let mut renames: BTreeMap<u64, BTreeMap<u64, (u64, usize)>> = BTreeMap::new();
    for copy in copies {
        let (from, to) = match to {
            Side::Stored => (copy.copy, copy.original),
            Side::Read => (copy.original, copy.copy),
        };
        if renames.entry(copy.bin).or_default().insert(from, (to, 0)).is_some() || from == to {
            return Err(invalid("ambiguous moved sequence in saved bin"));
        }
    }
    for (bin, mut entries) in renames {
        let children = bins.get_mut(&bin).and_then(|bin| bin.get_mut("children")).and_then(Value::as_array_mut);
        for entry in children.ok_or_else(|| invalid("missing saved source bin"))?.iter_mut().filter_map(|child| child.get_mut("Item")) {
            if let Some((to, found)) = entry.as_u64().and_then(|id| entries.get_mut(&id)) {
                *entry = (*to).into();
                *found += 1;
            }
        }
        if entries.values().any(|(_, found)| *found != 1) {
            return Err(invalid("missing or repeated moved sequence in saved bin"));
        }
    }
    Ok(())
}
