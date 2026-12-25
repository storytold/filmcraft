//! File ▸ Project Manager…: make a self-contained copy of a project.
//!
//! - **Collect Files and Copy to New Location** copies every media file the chosen sequences use
//!   (optionally their proxies and render previews) into one folder, and writes the project there
//!   with its paths pointing at the copies.
//! - **Consolidate and Transcode** writes only the used part of each clip (plus handles) with a
//!   transcode preset, and re-bases the clips' media time so every edit, keyframe and marker stays
//!   where it was.
//!
//! Both can exclude unused clips. A dry run reports the disk space before and after. The copy
//! runs as a background job; the project file is written last, with the outputs' fingerprints.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_media::MediaKind;
use filmcraft_project::{FileRecord, ItemId, ItemKind, MediaClip, MediaRef, Project};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, bad, bool_p, str_p, u64_p};
use crate::media_pool::Identify;
use crate::proxies::{Dest, Preset, ReservedOutput, preset, reserve_unique_path, unique_path};
use crate::{EngineError, Result, Session};

/// Media time used per item (min, max) across the sequences, following nested sequences.
pub fn used_ranges(p: &Project, seqs: &[ItemId]) -> (BTreeMap<ItemId, (Tick, Tick)>, BTreeSet<ItemId>) {
    let mut ranges: BTreeMap<ItemId, (Tick, Tick)> = BTreeMap::new();
    let mut used: BTreeSet<ItemId> = BTreeSet::new();
    let mut stack: Vec<ItemId> = seqs.to_vec();
    while let Some(sid) = stack.pop() {
        if !used.insert(sid) {
            continue;
        }
        let Some(seq) = p.sequence(sid) else { continue };
        for t in seq.all_tracks() {
            for ti in &t.items {
                let mut target = ti.item;
                match p.item(ti.item).map(|i| &i.kind) {
                    Some(ItemKind::Sequence(_)) => {
                        stack.push(ti.item);
                        continue;
                    }
                    Some(ItemKind::Subclip { parent, .. }) => {
                        used.insert(ti.item);
                        target = *parent;
                        // Loaded projects can nest subclips; keep every link up to the media (bounded like `resolve_media`).
                        let mut up = *parent;
                        for _ in 0..16 {
                            used.insert(up);
                            match p.item(up).map(|i| &i.kind) {
                                Some(ItemKind::Subclip { parent, .. }) => up = *parent,
                                _ => break,
                            }
                        }
                    }
                    Some(_) => {}
                    None => continue,
                }
                used.insert(target);
                let a = ti.source_time_at(ti.start);
                let b = ti.source_time_at(ti.end() - Tick(1));
                let (lo, hi) = (a.min(b), a.max(b) + Tick(1));
                let e = ranges.entry(target).or_insert((lo, hi));
                e.0 = e.0.min(lo);
                e.1 = e.1.max(hi);
            }
        }
    }
    (ranges, used)
}

struct Work {
    item: ItemId,
    src_path: String,
    out: String,
    /// Consolidate: the media range to write; None = copy the file.
    range: Option<TimeRange>,
    proxy: Option<(String, String)>,
    /// The read of the original that listed a proxy which records what it was made from
    /// ([`read_before_copy`]); the job takes the proxy along only while the file stays that read.
    pre: Option<FileRecord>,
    /// Why a proxy made from the original was not listed, where the job's result says so.
    unlisted: Option<&'static str>,
}

/// Why a read of an original can't take part in proving its copy is the file a proxy was made
/// from, if it can't: without a modification time nothing shows an edit in the file's middle,
/// which an identity can't see. Calculate lists no proxy on such a read before the copy, and the
/// job takes none along on one after it, so the two always agree.
fn untimed(read: &FileRecord) -> Option<&'static str> {
    read.stamp.is_none().then_some("the original's modification time can't be read, so its copy can't be proved unchanged")
}

/// What Collect Files reads of `m`'s original at `file` before it lists the proxy, from the disk
/// rather than the project's last read of it: `Ok(None)` for a proxy that records nothing it was
/// made from, which goes as it is; `Ok(Some(read))` where the read is the file the proxy was made
/// from, with its time known; otherwise the proxy stays behind, `Err(Some(why))` where it was made
/// from that file but the read can't prove a copy unchanged ([`untimed`]), and `Err(None)` where
/// it wasn't, or the file can't be read.
fn read_before_copy(m: &MediaClip, file: &str, services: &dyn crate::Services) -> std::result::Result<Option<FileRecord>, Option<&'static str>> {
    let Some(origin) = &m.proxy_made_from else { return Ok(None) };
    let pre = crate::media_pool::read_record(file, services, Identify::IfReadable).map_err(|_| None)?;
    if !origin.describes(&pre) {
        return Err(None);
    }
    untimed(&pre).map_or(Ok(Some(pre)), |why| Err(Some(why)))
}

/// Why a proxy listed by `pre`, a read with its time known, can't go with its original's copy, if
/// it can't. It goes only where the source stayed the file `pre` read across the copy (`post`,
/// read again once it is copied, has its time known and the same identity and stamp: an identity
/// can't see an edit in a file's middle) and the copy is that file (`copy`'s identity is `pre`'s).
fn left_behind(pre: &FileRecord, post: Option<&FileRecord>, copy: Option<&FileRecord>) -> Option<&'static str> {
    let changed = Some("the original changed while it was copied");
    let Some(post) = post else { return changed };
    if let Some(why) = untimed(post) {
        return Some(why);
    }
    if pre.describes(post) && copy.is_some_and(|copy| copy.identity == pre.identity) { None } else { changed }
}

/// Plan, estimate and (unless `dryRun`) run the Project Manager.
pub fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let dest = str_p(p, "destination").ok_or_else(|| bad("file.projectManager", "need `destination`"))?.to_string();
    let consolidate = match str_p(p, "mode").unwrap_or("collect") {
        "collect" => false,
        "consolidate" | "transcode" => true,
        m => return Err(bad("file.projectManager", format!("unknown mode `{m}` (collect | consolidate)"))),
    };
    let exclude_unused = bool_p(p, "excludeUnused").unwrap_or(true);
    let handles = u64_p(p, "handles").unwrap_or(30) as i64;
    let include_proxies = bool_p(p, "includeProxies").unwrap_or(!consolidate) && !consolidate;
    let include_previews = bool_p(p, "includePreviews").unwrap_or(false);
    let pr: &'static Preset =
        preset(str_p(p, "preset").unwrap_or(crate::proxies::DEFAULT_TRANSCODE_PRESET)).ok_or_else(|| bad("file.projectManager", "unknown preset"))?;
    let seqs: Vec<ItemId> = match p.get("sequences").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_u64).map(ItemId).collect(),
        None => s.project.sequences().map(|i| i.id).collect(),
    };
    if seqs.iter().any(|q| s.project.sequence(*q).is_none()) {
        return Err(bad("file.projectManager", "`sequences` must list sequence ids"));
    }
    let (ranges, used) = used_ranges(&s.project, &seqs);
    let name = str_p(p, "projectName")
        .map(str::to_string)
        .or_else(|| s.path.as_deref().and_then(|x| Path::new(x).file_stem()).map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| s.project.name.clone());
    let dest_dir = PathBuf::from(&dest);
    let project_path = dest_dir.join(format!("{name}.fcproj")).to_string_lossy().into_owned();

    // ---- the new project
    let mut proj = (*s.project).clone();
    if exclude_unused {
        // Scripts are project items too: a take can be the only user of a clip. Keep the
        // source's complete dependency chain, including parents of linked subclips.
        let scripts: Vec<ItemId> = proj.items.values().filter(|item| matches!(item.kind, ItemKind::Script(_))).map(|item| item.id).collect();
        let script_used = crate::project_tools::closure(&proj, &scripts);
        let keep: BTreeSet<ItemId> = proj
            .items
            .values()
            .filter(|i| {
                used.contains(&i.id)
                    || script_used.contains(&i.id)
                    || matches!(i.kind, ItemKind::Graphic { .. })
                    || (!matches!(i.kind, ItemKind::Media(_) | ItemKind::Subclip { .. } | ItemKind::Sequence(_)))
            })
            .map(|i| i.id)
            .collect();
        let drop: Vec<ItemId> = proj.items.keys().filter(|i| !keep.contains(i)).copied().collect();
        for i in drop {
            proj.items.remove(&i);
            proj.root.remove_item(i);
        }
    }
    // ---- work list and estimate
    let mut work = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    let mut original_bytes = 0u64;
    let mut result_bytes = 0u64;
    let fd_handles = |rate: filmcraft_time::FrameRate| Tick(rate.frame_duration().0 * handles);
    let ids: Vec<ItemId> = proj.items.keys().copied().collect();
    for id in ids {
        let Some(m) = proj.item(id).and_then(|i| i.as_media()).cloned() else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        // Project files carry stored paths; use only the media pool's resolved, policy-approved
        // pathname for filesystem I/O. Keep the stored path in the project itself.
        let source_path = s.media.follow(path).map_err(|why| EngineError::Other(format!("{path} is not opened: {why}")))?;
        let size = s.services.file_size(&source_path).unwrap_or(0);
        original_bytes += size;
        let file = Path::new(path);
        let stem = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| format!("media-{}", id.0));
        let ext = file.extension().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let transcode = consolidate && matches!(m.info.kind, MediaKind::Movie | MediaKind::AudioOnly) && ranges.contains_key(&id);
        let (out, range) = if transcode {
            let rate = m.frame_rate();
            let (lo, hi) = ranges[&id];
            let a = rate.snap((lo - fd_handles(rate)).max(Tick::ZERO));
            let b = (rate.snap(hi + fd_handles(rate) + rate.frame_duration() - Tick(1))).min(m.info.duration).max(a + rate.frame_duration());
            // named for what the transcode writes, which follows the file as it opens
            let opened = s.media.full_res_source(&s.project, id, &*s.services);
            let (_, ext) = crate::proxies::output_format(opened.as_ref().map_or(&m.info, |src| src.info()), pr);
            let out = unique_path(&dest_dir, &stem, "", ext, &taken).to_string_lossy().into_owned();
            result_bytes += estimate_bytes(&m, b - a, pr);
            (out, Some(TimeRange::from_bounds(a, b)))
        } else {
            result_bytes += size;
            (unique_path(&dest_dir, &stem, "", &ext, &taken).to_string_lossy().into_owned(), None)
        };
        taken.push(out.clone());
        // Only a proxy the job can take along is listed and counted: with an original copied
        // whole, one made from the original as it is on disk now, whatever the project last read
        // of it. The job checks again as it copies, since the file can change after this read.
        let (proxy, pre, unlisted) = match (&m.proxy, include_proxies && !transcode) {
            (Some(MediaRef::File { path: pp }), true) => match s.media.follow(pp) {
                Ok(resolved_proxy) if s.services.file_size(&resolved_proxy).is_ok() => match read_before_copy(&m, &source_path, &*s.services) {
                    Ok(pre) => {
                        let pf = Path::new(&resolved_proxy);
                        let ps = pf.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let pe = pf.extension().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let o = unique_path(&dest_dir.join("Proxies"), &ps, "", &pe, &taken).to_string_lossy().into_owned();
                        taken.push(o.clone());
                        let b = s.services.file_size(&resolved_proxy).unwrap_or(0);
                        original_bytes += b;
                        result_bytes += b;
                        (Some((resolved_proxy, o)), pre, None)
                    }
                    Err(why) => (None, None, why),
                },
                _ => (None, None, None),
            },
            _ => (None, None, None),
        };
        work.push(Work { item: id, src_path: source_path, out, range, proxy, pre, unlisted });
    }
    let previews = s.path.as_deref().map(crate::previews::dir_for_project).filter(|d| include_previews && d.is_dir());
    if let Some(d) = &previews {
        let b = dir_size(d).map_err(|e| EngineError::Other(format!("{}: {e}", d.display())))?;
        original_bytes += b;
        result_bytes += b;
    }
    let files: Vec<Value> = work
        .iter()
        .map(|w| json!({"item": w.item.0, "from": w.src_path, "to": w.out, "trim": w.range.map(|r| json!({"start": r.start.0, "end": r.end().0}))}))
        .collect();
    let summary = json!({
        "project": project_path,
        "mode": if consolidate { "consolidate" } else { "collect" },
        "originalBytes": original_bytes,
        "resultBytes": result_bytes,
        "files": files,
        "excluded": s.project.items.len() - proj.items.len(),
    });
    if bool_p(p, "dryRun").unwrap_or(false) {
        return Ok(summary);
    }
    if std::fs::symlink_metadata(&project_path).is_ok() && !bool_p(p, "overwrite").unwrap_or(false) {
        return Err(EngineError::Other(format!("{project_path} already exists")));
    }
    std::fs::create_dir_all(&dest_dir).map_err(|e| EngineError::Other(format!("{dest}: {e}")))?;

    // ---- the job
    let sources: BTreeMap<ItemId, filmcraft_media::SharedSource> =
        work.iter().filter(|w| w.range.is_some()).filter_map(|w| s.media.full_res_source(&s.project, w.item, &*s.services).map(|src| (w.item, src))).collect();
    if let Some(w) = work.iter().find(|w| w.range.is_some() && s.media.offline_status(w.item).is_some()) {
        return Err(EngineError::Other(format!("{} is offline; link it before consolidating", w.src_path)));
    }
    let total: u64 = work
        .iter()
        .map(|w| w.range.map_or(1, |r| proj.item(w.item).and_then(|i| i.as_media()).map_or(1, |m| crate::proxies::frame_count(m, Some(r)))))
        .sum::<u64>()
        + 1;
    let id = s.next_job_id();
    let job = crate::Job::new(id, format!("Project Manager: {name}"), crate::JobKind::Other);
    job.progress.total.store(total, Ordering::Relaxed);
    let (prog, res) = (job.progress.clone(), job.result.clone());
    let prev_dst = crate::previews::dir_for_project(&project_path);
    let services = s.services.clone();
    let media = s.media.clone();
    let run = move || {
        let t0 = web_time::Instant::now();
        let mut notes = Vec::new();
        let r = execute(
            proj,
            work,
            sources,
            previews.map(|d| (d, prev_dst)),
            JobEnv { project_path: &project_path, pr, prog: &prog, services: &*services, media: &media },
            &mut notes,
        );
        let secs = t0.elapsed().as_secs_f64();
        let r = r.map(|(bytes, warnings)| filmcraft_export::Report {
            path: project_path.clone(),
            frames: prog.done.load(Ordering::Relaxed),
            seconds: secs,
            bytes,
            render_fps: 0.0,
            warnings,
            ..Default::default()
        });
        if let Err(e) = &r {
            *prog.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
            // what was said about the copies up to the failure or cancel, an unfinished one that stays included
            *prog.warnings.lock().unwrap_or_else(|x| x.into_inner()) = notes;
        }
        *prog.status.lock().unwrap_or_else(|e| e.into_inner()) = match &r {
            Ok(_) => format!("Done in {secs:.1}s"),
            Err(e) => e.clone(),
        };
        prog.finished.store(true, Ordering::Relaxed);
        *res.lock().unwrap_or_else(|x| x.into_inner()) = Some(r);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    if bool_p(p, "wait").unwrap_or(false) || cfg!(target_arch = "wasm32") {
        run();
    } else {
        crate::export_tools::spawn_job(s, id, "filmcraft-project-manager", run)?;
    }
    let mut out = summary;
    out["job"] = json!(id);
    Ok(out)
}

/// What a consolidate job runs against, apart from the project and its work list.
struct JobEnv<'a> {
    project_path: &'a str,
    pr: &'a Preset,
    prog: &'a filmcraft_export::Progress,
    services: &'a dyn crate::Services,
    media: &'a crate::MediaPool,
}

#[cfg(test)]
thread_local! {
    /// A change of a file Collect Files copies, run in the job just before the copy, after the
    /// read that listed its proxy ([`execute`]).
    pub(crate) static BEFORE_COLLECT_COPIES: crate::media_pool::SeamCode = crate::media_pool::SeamCode::new(None);
    /// Where the job is cancelled, as from another thread.
    pub(crate) static CANCEL_IN: std::cell::Cell<Option<Copying>> = const { std::cell::Cell::new(None) };
}

/// What the job copies when it is cancelled.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Copying {
    LastItem,
    Trimmed,
    WholeInsteadOfTrimmed,
    Previews,
}

#[cfg(all(test, windows))]
thread_local! {
    /// Handles on the copies about to be removed, kept as another program would: each copy then stays.
    pub(crate) static HELD: std::cell::RefCell<Option<Vec<std::fs::File>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, windows))]
fn hold(path: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ_WRITE: u32 = 1 | 2;
    HELD.with_borrow_mut(|held| {
        if let Some(held) = held {
            held.push(std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ_WRITE).open(path).unwrap());
        }
    });
}

#[cfg(test)]
fn cancel_in(copying: Copying, prog: &filmcraft_export::Progress) {
    if CANCEL_IN.get() == Some(copying) {
        prog.cancel.store(true, Ordering::Relaxed);
    }
}

/// The file `item` names, as the project stores it.
fn media_file(item: &filmcraft_project::ProjectItem) -> Option<&str> {
    match &item.as_media()?.media {
        MediaRef::File { path } => Some(path),
        MediaRef::Generator(_) => None,
    }
}

/// A new file at the planned name `out`, numbered when that is taken on disk or planned for another
/// of the job's files. `original`: under this file's extension instead.
fn reserve(out: &str, original: Option<&str>, work: &[Work]) -> std::result::Result<ReservedOutput, String> {
    let taken: Vec<String> =
        work.iter().flat_map(|w| std::iter::once(&w.out).chain(w.proxy.as_ref().map(|(_, to)| to))).filter(|p| *p != out).cloned().collect();
    let name = |p: Option<&std::ffi::OsStr>| p.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let path = Path::new(out);
    let ext = name(original.map_or(path, Path::new).extension());
    reserve_unique_path(path.parent().unwrap_or(Path::new(".")), &name(path.file_stem()), "", &ext, &taken).map_err(|e| e.to_string())
}

/// Copy the file at `from` into the new file `to`, until `cancel` is set.
pub(crate) fn copy_into(from: &str, to: &ReservedOutput, cancel: &AtomicBool) -> std::io::Result<u64> {
    let file = to.file().ok_or(std::io::ErrorKind::NotFound)?;
    let mut from = std::fs::File::open(from)?;
    let mut bytes = 0;
    // a part at a time: a whole original can be many gigabytes
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("cancelled"));
        }
        match std::io::copy(&mut std::io::Read::take(&mut from, 16 << 20), &mut &*file)? {
            0 => break,
            n => bytes += n,
        }
    }
    // the name can have been given to another file meanwhile, and the project would use that one
    if !to.in_place() {
        return Err(std::io::Error::other(format!("{} was replaced while it was written", to.path().display())));
    }
    Ok(bytes)
}

/// `notes`: what is to be said about the copies made, also when the job then fails or is cancelled.
fn execute(
    mut proj: Project,
    work: Vec<Work>,
    sources: BTreeMap<ItemId, filmcraft_media::SharedSource>,
    previews: Option<(PathBuf, PathBuf)>,
    env: JobEnv<'_>,
    notes: &mut Vec<String>,
) -> std::result::Result<(u64, Vec<String>), String> {
    let JobEnv { project_path, pr, prog, services, media } = env;
    let mut bytes = 0;
    // how many proxies stayed behind, by why
    let mut behind: BTreeMap<&'static str, usize> = BTreeMap::new();
    let openers = filmcraft_codecs::openers();
    for w in &work {
        if prog.cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        *prog.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("{}", Path::new(&w.out).file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
        if let Some(d) = Path::new(&w.out).parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        #[cfg(test)]
        crate::media_pool::run_seam(&BEFORE_COLLECT_COPIES);
        if let Some(why) = w.unlisted {
            *behind.entry(why).or_default() += 1;
        }
        let mut out = w.out.clone();
        match w.range {
            None => {
                #[cfg(test)]
                if std::ptr::eq(w, &work[work.len() - 1]) {
                    cancel_in(Copying::LastItem, prog);
                }
                bytes += std::fs::copy(&w.src_path, &w.out).map_err(|e| format!("copying {}: {e}", w.src_path))?;
                prog.done.fetch_add(1, Ordering::Relaxed);
            }
            Some(r) => {
                let source = proj.item(w.item).filter(|i| i.as_media().is_some()).cloned().ok_or("item vanished")?;
                let src = sources.get(&w.item).cloned().ok_or_else(|| format!("{}: no source", source.name))?;
                let (src, loss) = crate::transcode_loss::watch(src);
                // Created by this job, and removed again unless kept: whatever else is or comes to
                // be at a planned name is left alone.
                let mut output = reserve(&w.out, None, &work)?;
                #[cfg(test)]
                cancel_in(Copying::Trimmed, prog);
                out = output.path().to_string_lossy().into_owned();
                let made = crate::proxies::transcode_with_file(&source, src, Some(r), Dest { path: &out, file: output.file() }, pr, prog);
                let rep = match made {
                    Ok(rep) => rep,
                    Err(e) => {
                        #[cfg(all(test, windows))]
                        hold(output.path());
                        notes.extend(output.discard().map(|left| format!("{}: {left}", source.name)));
                        return Err(e);
                    }
                };
                if let Some(why) = loss.first() {
                    // The copied project may outlive the originals, so a trimmed copy that lost
                    // some of its original doesn't go in it: the file itself does, as it is, and
                    // the clip's media time stays the original's.
                    #[cfg(all(test, windows))]
                    hold(output.path());
                    notes.extend(output.discard().map(|left| format!("{}: {left}", source.name)));
                    let mut whole = reserve(&w.out, media_file(&source), &work)?;
                    out = whole.path().to_string_lossy().into_owned();
                    #[cfg(test)]
                    cancel_in(Copying::WholeInsteadOfTrimmed, prog);
                    match copy_into(&w.src_path, &whole, &prog.cancel) {
                        Ok(n) => bytes += n,
                        Err(e) => {
                            #[cfg(all(test, windows))]
                            hold(whole.path());
                            notes.extend(whole.discard().map(|left| format!("{}: {left}", source.name)));
                            return Err(if prog.cancel.load(Ordering::Relaxed) {
                                "cancelled".into()
                            } else {
                                format!("copying {}: {e} (its trimmed copy was incomplete: {why})", w.src_path)
                            });
                        }
                    }
                    whole.preserve();
                    notes.push(format!("{}: copied whole, not trimmed: {why}", source.name));
                } else {
                    output.preserve();
                    bytes += rep.bytes;
                    notes.extend(rep.warnings);
                    // the clip now starts at the range start: shift its uses, take the new file's info
                    proj.shift_media_time(w.item, r.start);
                    let b = std::fs::read(&out).map_err(|e| format!("{out}: {e}"))?;
                    let fname = Path::new(&out).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let info = filmcraft_media::open_bytes(&fname, b.into(), &openers).map_err(|e| format!("{out}: {e}"))?.info().clone();
                    if let Some(mm) = proj.item_mut(w.item).and_then(|i| i.as_media_mut()) {
                        mm.info = info;
                        mm.detach_proxy();
                    }
                }
            }
        }
        let record = crate::media_pool::read_record(&out, services, Identify::IfReadable).ok();
        // A proxy listed by a read of its original goes along only while the source stayed that
        // file across the copy and the copy is that file; its copy then records the original's
        // copy as what it was made from.
        let proxy = match (&w.proxy, w.range, &w.pre) {
            // a proxy of an older build records nothing it was made from, and goes as it is
            (Some(proxy), None, None) => Some((proxy, None)),
            (Some(proxy), None, Some(pre)) => {
                let post = crate::media_pool::read_record(&w.src_path, services, Identify::IfReadable).ok();
                match left_behind(pre, post.as_ref(), record.as_ref()) {
                    None => Some((proxy, record.clone())),
                    Some(why) => {
                        *behind.entry(why).or_default() += 1;
                        None
                    }
                }
            }
            _ => None,
        };
        if let Some(((from, to), _)) = &proxy {
            bytes += std::fs::create_dir_all(Path::new(to).parent().unwrap_or(Path::new(".")))
                .and_then(|_| std::fs::copy(from, to))
                .map_err(|e| format!("copying {from}: {e}"))?;
        }
        if let Some(mm) = proj.item_mut(w.item).and_then(|i| i.as_media_mut()) {
            mm.media = MediaRef::File { path: out };
            mm.offline = false;
            mm.identity = record.as_ref().and_then(|r| r.identity);
            mm.last_read = record;
            match proxy {
                Some(((_, to), origin)) => mm.attach_proxy(MediaRef::File { path: to.clone() }, origin),
                None => {
                    mm.detach_proxy();
                }
            }
        }
    }
    if let Some((from, to)) = previews {
        #[cfg(test)]
        cancel_in(Copying::Previews, prog);
        bytes += copy_dir(&from, &to).map_err(|e| format!("copying previews: {e}"))?;
    }
    // cancelled during the last item or the previews: no project, as when cancelled between items
    if prog.cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let stored = crate::doc_path::project_for_document(&proj, Some(project_path), |p| media.follow(p));
    let data = filmcraft_format::encode(&stored, false);
    filmcraft_format::atomic_write(Path::new(project_path), &data).map_err(|e| format!("{project_path}: {e}"))?;
    prog.done.fetch_add(1, Ordering::Relaxed);
    let warnings =
        behind.into_iter().map(|(why, n)| format!("{n} proxy file{} left behind: {why}", if n == 1 { "" } else { "s" })).chain(std::mem::take(notes)).collect();
    Ok((bytes + data.len() as u64, warnings))
}

fn estimate_bytes(m: &filmcraft_project::MediaClip, dur: Tick, pr: &Preset) -> u64 {
    let secs = dur.seconds().max(0.0);
    let audio = m.info.audio().map_or(0.0, |a| a.sample_rate as f64 * 2.0 * 2.0 * secs);
    let Some(v) = &m.info.video else { return audio as u64 };
    let fps = v.frame_rate.num as f64 / v.frame_rate.den.max(1) as f64;
    let px = (v.width * v.height) as f64 * (pr.scale * pr.scale) as f64;
    let mbps = match pr.format {
        filmcraft_export::Format::ProRes => filmcraft_export::prores_profile(pr.prores).nominal_mbps_1080p30() * px / (1920.0 * 1080.0) * fps / 29.97,
        _ => (px / 200.0).max(800.0) / 1000.0,
    };
    (mbps * 1e6 / 8.0 * secs + audio) as u64
}

/// How deep the folder walks below go (a preview folder is one level, or a few).
const MAX_DIR_DEPTH: u32 = 32;

fn dir_size(d: &Path) -> std::io::Result<u64> {
    dir_size_at(d, 0)
}

/// Bytes under `d`, not following symbolic links (a link back to an ancestor would otherwise
/// repeat the walk over and over).
fn dir_size_at(d: &Path, depth: u32) -> std::io::Result<u64> {
    if depth > MAX_DIR_DEPTH {
        // same limit as copy_dir, so a dry run reports what the job would fail on
        return Err(std::io::Error::other("folder is nested too deeply to copy completely"));
    }
    let Ok(rd) = std::fs::read_dir(d) else { return Ok(0) };
    let mut n = 0;
    for e in rd.filter_map(|e| e.ok()) {
        n += match e.file_type() {
            Ok(t) if t.is_dir() => dir_size_at(&e.path(), depth + 1)?,
            // links are not followed (copy_dir skips them): the tree is the project's own previews
            Ok(t) if t.is_symlink() => 0,
            _ => e.metadata().map_or(0, |m| m.len()),
        };
    }
    Ok(n)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<u64> {
    copy_dir_at(from, to, 0)
}

/// Copy the files under `from`, following no symbolic links (to folders they could loop, to files they could read from anywhere).
fn copy_dir_at(from: &Path, to: &Path, depth: u32) -> std::io::Result<u64> {
    if depth > MAX_DIR_DEPTH {
        return Err(std::io::Error::other("folder is nested too deeply to copy completely"));
    }
    // the root is not a link either: a link there would read some other folder into the project
    if std::fs::symlink_metadata(from)?.file_type().is_symlink() {
        return Ok(0);
    }
    std::fs::create_dir_all(to)?;
    let mut n = 0;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let p = e.path();
        let t = e.file_type()?;
        if t.is_dir() {
            n += copy_dir_at(&p, &to.join(e.file_name()), depth + 1)?;
        } else if t.is_symlink() {
            // previews are files this program wrote: a link was put there, and its target is not ours to copy
            continue;
        } else {
            n += std::fs::copy(&p, to.join(e.file_name()))?;
        }
    }
    Ok(n)
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "file.projectManager",
        label: "Project Manager…",
        menu: &["File"],
        shortcut: None,
        params: r#"{"destination":str,"mode":"collect|consolidate","sequences":[id]?,"excludeUnused":bool=true,"handles":frames=30,"preset":"prores_lt|prores_hq|h264|…","includeProxies":bool,"includePreviews":bool=false,"projectName":str?,"dryRun":bool=false,"overwrite":bool=false,"wait":bool=false}"#,
        enabled: |s| if s.project.sequences().next().is_some() { Ok(()) } else { Err("the project has no sequences".into()) },
        run,
        journal: false,
        named: crate::commands::NamedKeys::NONE,
    }]
}

#[cfg(all(test, unix))]
mod folder_walk_tests {
    use super::*;

    #[test]
    fn links_back_to_an_ancestor_are_not_walked() {
        let dir = std::env::temp_dir().join(format!("fc-pm-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/f.bin"), [0u8; 10]).unwrap();
        for i in 0..8 {
            std::os::unix::fs::symlink(&dir, dir.join(format!("a/loop{i}"))).unwrap();
            std::os::unix::fs::symlink(&dir, dir.join(format!("a/b/loop{i}"))).unwrap();
        }
        assert_eq!(dir_size(&dir).unwrap(), 10);
        let out = dir.join("copy-out");
        assert_eq!(copy_dir(&dir.join("a"), &out).unwrap(), 10);
        assert!(out.join("b/f.bin").exists() && !out.join("loop0").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_links_are_skipped_and_a_too_deep_folder_is_an_error() {
        let dir = std::env::temp_dir().join(format!("fc-pm-walk2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("f.bin"), [0u8; 10]).unwrap();
        std::os::unix::fs::symlink(dir.join("f.bin"), dir.join("a/link.bin")).unwrap();
        // a link to a file is not followed: it could name any file the user can read
        assert_eq!(dir_size(&dir.join("a")).unwrap(), 0);
        assert_eq!(copy_dir(&dir.join("a"), &dir.join("a-out")).unwrap(), 0);
        assert!(!dir.join("a-out/link.bin").exists());
        // nor is a link standing for the folder itself
        std::os::unix::fs::symlink(&dir, dir.join("root-link")).unwrap();
        assert_eq!(copy_dir(&dir.join("root-link"), &dir.join("root-out")).unwrap(), 0);
        assert!(!dir.join("root-out").exists());
        let mut deep = dir.join("deep");
        for _ in 0..=MAX_DIR_DEPTH + 1 {
            deep.push("d");
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f.bin"), [0u8; 1]).unwrap();
        assert!(dir_size(&dir.join("deep")).is_err());
        assert!(copy_dir(&dir.join("deep"), &dir.join("out")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, unix))]
mod dangling_link_tests {
    #[test]
    fn a_dangling_link_in_the_destination_is_a_taken_name() {
        let dir = std::env::temp_dir().join(format!("fc-pm-dangling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("elsewhere.mov");
        std::os::unix::fs::symlink(&victim, dir.join("clip.mov")).unwrap();
        let p = crate::proxies::unique_path(&dir, "clip", "", "mov", &[]);
        assert_eq!(p, dir.join("clip 2.mov"), "the name behind a dangling link is not free");
        assert!(!victim.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
