//! Limits on how many earlier versions a folder keeps.
//!
//! [`clean_up`] retires the versions past the limits, and deletes the records only they use. Their
//! manifests stay, so that the history still reads back to the start. [`CATALOG`] says which
//! versions are retired, and is published before any record goes: a cleanup that stops part way
//! leaves files to delete, never a version that looks whole.
//!
//! It is safe beside an editor that saves. Choosing what to delete takes no lock. The writer lock
//! is held for moments, and whatever was saved since then keeps its records.
use super::revisions::{self, Revision};
use super::{MANIFEST_LIMIT, Manifest, ROOT, check_manifest, digest, invalid, read_member, read_records, recovery};
use filmcraft_project::{Bin, BinEntry, Project};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};
use std::{fs, io, thread};

const CATALOG: &str = "recovery-retention.json";
/// How long deleting records may keep a save waiting, and how long saves then have to get in.
/// Well within the time [`revisions::writer`] waits.
const HOLD: Duration = Duration::from_millis(50);
const PAUSE: Duration = Duration::from_millis(50);
/// How long a cleanup waits for a save: one of a big project can take seconds.
const PATIENCE: Duration = Duration::from_secs(60);

/// How many backups of its bins a folder keeps. A save makes one of each bin it changes: the bin
/// as it was before. A save that changes no bin makes one of the root bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
    /// Whether [`clean_up`] does anything.
    pub enabled: bool,
    /// The most backups of all bins together.
    pub max_bin_backups: u32,
    /// The most backups of one bin. A backup that goes past this is still kept if it's of another
    /// bin too, one that isn't.
    pub versions_per_bin: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self { enabled: true, max_bin_backups: 2_000, versions_per_bin: 2_000 }
    }
}

impl RetentionPolicy {
    /// What a cleanup leaves of each limit, so that the next saves don't each need another one.
    fn targets(self) -> (u64, u64) {
        let target = |limit: u32| u64::from(limit - limit / 10);
        (target(self.max_bin_backups), target(self.versions_per_bin))
    }
}

#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    policy: RetentionPolicy,
    /// The versions to keep whatever the policy says.
    kept: BTreeSet<String>,
    /// The number of the live revision at the last cleanup. Versions up to it are retired, unless
    /// they're `retained`.
    through: Option<u64>,
    retained: BTreeSet<String>,
    /// Of each bin's backups ([`Revision::bin_backups`]), those that no longer count.
    discounted: BTreeMap<u64, u64>,
    /// Whether the last cleanup may have left records to delete.
    unfinished: bool,
}

impl Catalog {
    pub(super) fn read(folder: &Path) -> io::Result<Self> {
        match read_member(&folder.join(CATALOG), MANIFEST_LIMIT) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    fn write(&self, folder: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid("too many kept versions"));
        }
        crate::atomic_write(&folder.join(CATALOG), &bytes)
    }

    /// Whether the version `hash`, the revision `number`, still has all its records.
    pub(super) fn has(&self, number: u64, hash: &str) -> bool {
        self.through.is_none_or(|through| number > through) || self.retained.contains(hash)
    }

    /// Whether a folder with the live revision `head` has anything to clean up.
    fn due(&self, head: &Revision) -> bool {
        let (mut total, mut most) = (0u64, 0);
        for (bin, &made) in &head.bin_backups {
            let count = made.saturating_sub(self.discounted.get(bin).copied().unwrap_or(0));
            total = total.saturating_add(count);
            most = most.max(count);
        }
        let RetentionPolicy { enabled, max_bin_backups, versions_per_bin } = self.policy;
        enabled && (self.unfinished || total > u64::from(max_bin_backups) || most > u64::from(versions_per_bin))
    }
}

/// How many backups the folder at `folder` keeps.
pub fn retention_policy(folder: &Path) -> io::Result<RetentionPolicy> {
    Ok(Catalog::read(folder)?.policy)
}

/// Change how many backups the folder at `folder` keeps, from the next [`clean_up`] on.
pub fn set_retention_policy(folder: &Path, policy: RetentionPolicy) -> io::Result<()> {
    if policy.max_bin_backups == 0 || policy.versions_per_bin == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a project folder keeps at least one backup"));
    }
    let _guard = revisions::writer(folder)?;
    Catalog { policy, ..Catalog::read(folder)? }.write(folder)
}

/// Keep the version `revision`, one of [`super::history`]'s, whatever the policy says, or stop
/// doing so.
pub fn keep_version(folder: &Path, revision: &str, keep: bool) -> io::Result<()> {
    let _guard = revisions::writer(folder)?;
    let mut catalog = Catalog::read(folder)?;
    if !keep {
        catalog.kept.remove(revision);
    } else if recovery::walk(folder, |hash, m| Ok(hash == revision && catalog.has(m.number(), hash)))?.is_some() {
        catalog.kept.insert(revision.to_owned());
    } else {
        return Err(invalid("that version isn't in the project history"));
    }
    catalog.write(folder)
}

/// If the folder at `folder` has more backups than its [`RetentionPolicy`] allows, retire the
/// oldest and delete the records that only they use. Returns how many files it deleted.
///
/// Run this in the background after opening or saving: it reads the live revision and the whole
/// history. An editor can save meanwhile.
///
/// If the live revision is damaged, or a version that stays is missing records, nothing goes: an
/// older version may have the only good copy.
///
/// The live revision always stays. So do the versions in [`keep_version`], the cuts that sequence
/// moves left to recover, and what a pending move relies on
/// ([`super::TransferSave::pending_sources`]). None of them counts towards the limits.
pub fn clean_up(folder: &Path) -> io::Result<usize> {
    match clean_up_with(folder, None, |record| fs::remove_file(record))? {
        CleanupOutcome::Completed(n) => Ok(n),
        CleanupOutcome::Cancelled => Err(io::ErrorKind::Interrupted.into()),
    }
}

/// [`clean_up`], deleting each record with `delete`.
fn clean_up_with(
    folder: &Path,
    confirmed: Option<(&str, &std::sync::atomic::AtomicBool)>,
    mut delete: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<CleanupOutcome> {
    let (mut deleted, mut failed) = (0, None);
    'plan: loop {
        let catalog = Catalog::read(folder)?;
        let mut plan = match Plan::new(folder, &catalog) {
            Ok(Some(plan)) => plan,
            Ok(None) if confirmed.is_some() && deleted == 0 => return Err(invalid("cleanup no longer due, preview again")),
            Ok(None) => return failed.map_or(Ok(CleanupOutcome::Completed(deleted)), Err),
            // Another cleanup may have deleted what this one read.
            Err(_) if Catalog::read(folder)? != catalog => continue,
            Err(e) => return Err(e),
        };
        if let Some((token, _)) = confirmed
            && plan.token(&catalog)? != token
        {
            return Err(invalid("backup history changed, preview cleanup again"));
        }
        let mut published = Catalog { through: Some(plan.number), retained: plan.retained.clone(), discounted: plan.discounted.clone(), ..catalog.clone() };
        {
            let _guard = revisions::writer_within(folder, PATIENCE)?;
            if let Some((_, cancel)) = confirmed {
                revisions::read_base(folder, &plan.head)?;
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(CleanupOutcome::Cancelled);
                }
            }
            if Catalog::read(folder)? != catalog || !plan.catch_up(folder)? {
                continue;
            }
            published.unfinished = !plan.garbage.is_empty();
            published.write(folder)?;
        }
        while !plan.garbage.is_empty() {
            thread::sleep(PAUSE);
            let _guard = revisions::writer_within(folder, PATIENCE)?;
            if !plan.catch_up(folder)? {
                continue 'plan;
            }
            let start = Instant::now();
            while start.elapsed() < HOLD
                && let Some(hash) = plan.garbage.pop_first()
            {
                match delete(&folder.join(hash)) {
                    Ok(()) => deleted += 1,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => failed = Some(e),
                }
            }
        }
        if let Some(e) = failed {
            return Err(e); // and the next cleanup tries again
        }
        if published.unfinished {
            let _guard = revisions::writer_within(folder, PATIENCE)?;
            // Another cleanup may be under way since.
            if Catalog::read(folder)? == published {
                Catalog { unfinished: false, ..published }.write(folder)?;
            }
        }
        return Ok(CleanupOutcome::Completed(deleted));
    }
}

/// What a cleanup does to the history of one live revision.
struct Plan {
    /// The live revision it was made for, and its number.
    head: String,
    number: u64,
    /// The live revision it has caught up with since.
    seen: String,
    retained: BTreeSet<String>,
    discounted: BTreeMap<u64, u64>,
    retiring: usize,
    /// The records to delete.
    garbage: BTreeSet<String>,
}

impl Plan {
    fn token(&self, catalog: &Catalog) -> io::Result<String> {
        Ok(digest(&serde_json::to_vec(&(&self.head, catalog, &self.garbage, &self.retained))?))
    }

    /// The cleanup of a folder with the catalog `catalog`, unless nothing is due.
    fn new(folder: &Path, catalog: &Catalog) -> io::Result<Option<Self>> {
        let bytes = read_member(&folder.join(ROOT), MANIFEST_LIMIT)?;
        let live = manifest(&bytes)?;
        let Some(head) = live.revision.as_ref().filter(|head| catalog.due(head)) else { return Ok(None) };
        let mut chosen = Chosen::new(catalog.policy);
        // A version is named only by ones saved after it, so those to keep are known when they
        // come up.
        let mut keep: BTreeSet<_> = catalog.kept.union(&head.pending_sources).cloned().collect();
        let mut snapshots = BTreeSet::new();
        let (mut retained, mut visited) = (BTreeSet::new(), BTreeSet::new());
        let (mut used, mut unused) = (HashSet::new(), HashSet::new());
        let mut retiring = 0;
        let mut child: Option<BTreeMap<u64, u64>> = None;
        recovery::walk_from(folder, bytes.clone(), |hash, m| {
            let revision = m.revision.as_ref();
            let made = revision.map(|r| r.bin_backups.clone()).unwrap_or_default();
            let stays = match &child {
                None => true, // the live revision
                Some(_) if keep.contains(hash) => true,
                Some(_) if !catalog.has(m.number(), hash) => false,
                Some(child) => chosen.take(child.iter().filter(|(bin, n)| made.get(bin) != Some(n)).map(|(bin, _)| *bin).collect()),
            };
            if !stays && catalog.has(m.number(), hash) {
                retiring += 1;
            }
            if stays {
                retained.insert(hash.to_owned());
            }
            collect(if stays { &mut used } else { &mut unused }, m);
            for backup in revision.into_iter().flat_map(|r| &r.moves) {
                keep.insert(backup.saved_source.clone());
                // A revision, or a cut written out for the move.
                keep.insert(backup.snapshot.clone());
                snapshots.insert(backup.snapshot.clone());
            }
            visited.insert(hash.to_owned());
            child = Some(made);
            Ok(false)
        })?;
        if !keep.difference(&snapshots).all(|hash| visited.contains(hash)) {
            return Err(invalid("a version to keep isn't in the project history"));
        }
        for hash in snapshots.difference(&visited) {
            collect(&mut used, &recovery::move_backup(folder, hash)?);
        }
        // An older version may be the only usable one. Check the assembled project
        // just as opening does, even when every payload still matches its digest.
        read_records(folder, &live)
            .and_then(|records| super::decode_at(folder, records, &folder.join(ROOT)))
            .map_err(|e| invalid(format!("the project has a damaged record: {e}")))?;
        let is_there = |hash: &String| fs::symlink_metadata(folder.join(hash)).is_ok_and(|m| m.is_file() && m.len() > 0);
        if used.iter().chain(&visited).chain(&snapshots).any(|hash| !is_there(hash) && *hash != digest(&bytes)) {
            return Err(invalid("a version to keep is missing records"));
        }
        let present = digests_in(folder)?;
        let garbage = unused.into_iter().filter(|hash| present.contains(hash) && !used.contains(hash) && !visited.contains(hash)).collect();
        let discounted = chosen.discount(&head.bin_backups);
        let hash = digest(&bytes);
        Ok(Some(Self { retiring, seen: hash.clone(), head: hash, number: head.number, retained, discounted, garbage }))
    }

    /// Spare the records of what was saved since. `false` if this can't go on: make another plan.
    /// Hold the writer lock.
    fn catch_up(&mut self, folder: &Path) -> io::Result<bool> {
        let bytes = read_member(&folder.join(ROOT), MANIFEST_LIMIT)?;
        let hash = digest(&bytes);
        if hash == self.seen {
            return Ok(true);
        }
        let mut simple = true;
        let found = recovery::walk_from(folder, bytes, |hash, m| {
            if hash == self.head {
                return Ok(true);
            }
            for record in m.hashes() {
                self.garbage.remove(record);
            }
            // One that keeps other versions may keep one this would retire.
            simple &= m.revision.as_ref().is_none_or(|r| r.moves.is_empty() && r.pending_sources.is_subset(&self.retained));
            Ok(false)
        })?;
        self.seen = hash;
        Ok(found.is_some() && simple)
    }
}

/// The backups to keep, chosen newest first.
struct Chosen {
    /// The most of all bins, and of each.
    targets: (u64, u64),
    total: u64,
    of_bin: BTreeMap<u64, u64>,
    full: bool,
}

impl Chosen {
    fn new(policy: RetentionPolicy) -> Self {
        Self { targets: policy.targets(), total: 0, of_bin: BTreeMap::new(), full: false }
    }

    /// Whether to keep the version that backs up `bins`. One from before they were recorded backs
    /// up none. The newest stays even if it backs up more bins than the limit.
    fn take(&mut self, bins: Vec<u64>) -> bool {
        self.full |= self.total > 0 && self.total + bins.len() as u64 > self.targets.0;
        let spare = |bin| self.of_bin.get(bin).is_none_or(|n| *n < self.targets.1);
        if self.full || !(bins.is_empty() || bins.iter().any(spare)) {
            return false;
        }
        self.total += bins.len() as u64;
        for bin in bins {
            *self.of_bin.entry(bin).or_default() += 1;
        }
        true
    }

    /// Of the backups `made` of each bin, those that don't count any more.
    fn discount(&self, made: &BTreeMap<u64, u64>) -> BTreeMap<u64, u64> {
        // One kept past the limit for another bin's sake doesn't count, or it would be due again.
        let counted = |bin| self.of_bin.get(bin).map_or(0, |n| *n.min(&self.targets.1));
        made.iter().map(|(bin, n)| (*bin, n.saturating_sub(counted(bin)))).collect()
    }
}

fn manifest(bytes: &[u8]) -> io::Result<Manifest> {
    let manifest = serde_json::from_slice(bytes)?;
    check_manifest(&manifest)?;
    Ok(manifest)
}

fn collect(hashes: &mut HashSet<String>, manifest: &Manifest) {
    for hash in manifest.hashes() {
        if !hashes.contains(hash) {
            hashes.insert(hash.clone());
        }
    }
}

/// The members of the folder named by a digest.
fn digests_in(folder: &Path) -> io::Result<HashSet<String>> {
    let mut names = HashSet::new();
    for entry in fs::read_dir(folder)? {
        if let Ok(name) = entry?.file_name().into_string()
            && super::is_digest(&name)
        {
            names.insert(name);
        }
    }
    Ok(names)
}

/// The bins of `before` that a save from the records `old` to `new` changes: their own, or one of
/// an item in them.
pub(super) fn changed_bins(before: &Project, old: &Manifest, new: &Manifest) -> BTreeSet<u64> {
    fn changed(old: &[(u64, String)], new: &[(u64, String)]) -> BTreeSet<u64> {
        let new: BTreeSet<_> = new.iter().collect();
        old.iter().filter(|record| !new.contains(record)).map(|(id, _)| *id).collect()
    }
    let mut bins = changed(&old.bins, &new.bins);
    let items = changed(&old.items, &new.items);
    let mut pending = vec![&before.root];
    while let Some(Bin { id, children, .. }) = pending.pop() {
        for child in children {
            match child {
                BinEntry::Bin(child) => pending.push(child),
                BinEntry::Item(item) if items.contains(&item.0) => {
                    bins.insert(id.0);
                }
                BinEntry::Item(_) => {}
            }
        }
    }
    if bins.is_empty() {
        bins.insert(before.root.id.0);
    }
    bins
}

/// Count newly retired versions and unique records without changing the catalog.
/// A confirmation covers only this exact plan.
pub fn preview_cleanup(folder: &Path, expected: &str) -> io::Result<Option<(usize, usize, String)>> {
    revisions::read_base(folder, expected)?;
    let catalog = Catalog::read(folder)?;
    let Some(plan) = Plan::new(folder, &catalog)? else { return Ok(None) };
    if plan.head != expected {
        return Err(invalid("project changed during preview"));
    }
    Ok(Some((plan.retiring, plan.garbage.len(), plan.token(&catalog)?)))
}

/// Result of running a backup cleanup successfully or stopping before publication.
#[derive(Debug, PartialEq, Eq)]
pub enum CleanupOutcome {
    /// Number of records deleted. Retiring versions can free zero records.
    Completed(usize),
    /// Cancellation observed before publishing the updated catalog.
    Cancelled,
}

/// Apply a confirmed preview on a worker, refusing any changed deletion set.
pub fn clean_up_confirmed(folder: &Path, token: &str, cancel: &std::sync::atomic::AtomicBool) -> io::Result<CleanupOutcome> {
    clean_up_with(folder, Some((token, cancel)), |record| fs::remove_file(record))
}

/// Update the displayed policy only if neither the project nor its settings changed.
pub fn configure_retention(folder: &Path, expected: &str, previous: RetentionPolicy, policy: RetentionPolicy) -> io::Result<()> {
    let _guard = revisions::writer(folder)?;
    revisions::read_base(folder, expected)?;
    let mut catalog = Catalog::read(folder)?;
    if catalog.policy != previous {
        return Err(invalid("backup limits changed, reopen settings"));
    }
    if policy.max_bin_backups == 0 || policy.versions_per_bin == 0 {
        return Err(invalid("keep at least one backup"));
    }
    catalog.policy = policy;
    catalog.write(folder)
}

#[cfg(test)]
mod tests {
    use super::super::{FolderSnapshot, history, pack};
    use super::*;
    use filmcraft_project::ProjectView;

    #[test]
    fn a_record_saved_again_after_its_version_was_retired_is_spared() {
        let dir = tempfile::tempdir().unwrap();
        let (source, folder) = (dir.path().join("source.fcproj"), dir.path().join("folder"));
        let mut project = Project::new("Feature");
        let bin = project.add_bin("Cuts", None);
        let cut = project.new_sequence("Reel", Default::default(), 1, 1, Some(bin));
        fs::write(&source, crate::encode(&project, false)).unwrap();
        pack(&source, &folder, revisions::publish).unwrap();
        let (mut session, _) = FolderSnapshot::open(&folder.join(ROOT)).unwrap();
        let view = ProjectView::default();
        let mut save = |frame| {
            let mut next = project.clone();
            next.sequence_mut(cut).unwrap().start_timecode = frame;
            session.save(&project, &view, &next, &view).unwrap();
            project = next;
            let head = manifest(&fs::read(folder.join(ROOT)).unwrap()).unwrap();
            head.items.iter().find(|(id, _)| *id == cut.0).unwrap().1.clone()
        };
        let records: Vec<_> = (1..=5).map(&mut save).collect();
        set_retention_policy(&folder, RetentionPolicy { enabled: true, max_bin_backups: 1, versions_per_bin: 1 }).unwrap();

        // A cleanup chooses, says which versions are retired, and ends there.
        let catalog = Catalog::read(&folder).unwrap();
        let mut plan = Plan::new(&folder, &catalog).unwrap().unwrap();
        assert!(plan.catch_up(&folder).unwrap());
        Catalog { through: Some(plan.number), retained: plan.retained.clone(), unfinished: true, ..catalog }.write(&folder).unwrap();
        assert!([0, 1, 2].iter().all(|n| plan.garbage.contains(&records[*n])));

        // Saved as it was once, the cut has the record of a version that's gone.
        assert_eq!(save(2), records[1]);
        assert!(plan.catch_up(&folder).unwrap());
        assert!(!plan.garbage.contains(&records[1]) && plan.garbage.contains(&records[0]));
        // The next one ends what that one began, and keeps the record too.
        clean_up(&folder).unwrap();
        assert!(!Catalog::read(&folder).unwrap().unfinished);
        assert_eq!([0, 1, 2, 4].map(|n| folder.join(&records[n]).exists()), [false, true, false, true]);
        assert_eq!(FolderSnapshot::open(&folder.join(ROOT)).unwrap().1.project.sequence(cut).unwrap().start_timecode, 2);
        let mut versions = 0;
        history(&folder, |_, _| {
            versions += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(versions, 2);

        // A plan for a revision the folder has gone back from is no use.
        fs::write(folder.join(ROOT), fs::read(folder.join(&plan.head)).unwrap()).unwrap();
        plan.head = plan.seen.clone();
        assert!(!plan.catch_up(&folder).unwrap());
    }

    /// A record that couldn't be deleted is still an error when, meanwhile, cleanup is turned off.
    #[test]
    fn a_failed_deletion_is_told_when_nothing_is_due_any_more() {
        let dir = tempfile::tempdir().unwrap();
        let (source, folder) = (dir.path().join("source.fcproj"), dir.path().join("folder"));
        let mut project = Project::new("Feature");
        let cut = project.new_sequence("Reel", Default::default(), 1, 1, None);
        fs::write(&source, crate::encode(&project, false)).unwrap();
        pack(&source, &folder, revisions::publish).unwrap();
        let (mut session, _) = FolderSnapshot::open(&folder.join(ROOT)).unwrap();
        let view = ProjectView::default();
        let first = fs::read(folder.join(ROOT)).unwrap();
        for frame in 1..=5 {
            let mut next = project.clone();
            next.sequence_mut(cut).unwrap().start_timecode = frame;
            session.save(&project, &view, &next, &view).unwrap();
            project = next;
        }
        let policy = RetentionPolicy { enabled: true, max_bin_backups: 1, versions_per_bin: 1 };
        set_retention_policy(&folder, policy).unwrap();
        let mut tried = 0;
        let cleaned = clean_up_with(&folder, None, |_| {
            tried += 1;
            // Before the next record it looks again, at another version of the project.
            fs::write(folder.join(ROOT), &first).unwrap();
            Catalog { policy: RetentionPolicy { enabled: false, ..policy }, ..Catalog::read(&folder)? }.write(&folder)?;
            thread::sleep(HOLD);
            Err(io::Error::other("in use"))
        });
        assert_eq!(tried, 1);
        assert_eq!(cleaned.unwrap_err().to_string(), "in use");
    }

    #[test]
    fn a_backup_past_one_bins_limit_for_anothers_sake_does_not_count() {
        let policy = RetentionPolicy { enabled: true, max_bin_backups: 100, versions_per_bin: 2 };
        let mut chosen = Chosen::new(policy);
        assert_eq!([vec![1], vec![1], vec![1], vec![1, 2]].map(|bins| chosen.take(bins)), [true, true, false, true]);
        let made = [(1, 4), (2, 1)].into();
        let catalog = Catalog { policy, discounted: chosen.discount(&made), ..Default::default() };
        let count = |bin: u64| made[&bin] - catalog.discounted[&bin];
        assert_eq!((count(1), count(2)), (2, 1), "nothing more is due");
    }
}
