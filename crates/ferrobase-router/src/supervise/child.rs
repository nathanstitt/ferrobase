//! The start and the end of one shard (rulings 16, 18, 26, 45 and 47). Before the spawn the router makes
//! `run/<shard>/<generation>/` and `shards/<name>/{home,tmp}` (0700) and gives them to the slot; after the spawn it
//! writes the pid file `run/<shard>/<generation>.pid` (a temp file and a rename) and waits for the ready line. After the
//! exit it gives the directories back to the router's uid, deletes them and the pid file, frees the slot, and sends the
//! exit. A slot is free only after its directories went back (checklist 8).
use std::{
    io,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

use ferrobase_shard_protocol::{READY_EVENT, Ready};
use tokio::sync::{mpsc, oneshot, watch};

use super::{
    BACK_OFF_FIRST, BACK_OFF_MOST, BUSY_REST, CRASH_WINDOW, Inner, Live, LostShard, MAX_NUMBER, READY_WAIT, ShardExit, ShardHandle,
    ShardKey, SuperviseError, lock, logs, socket_paths,
};
use crate::{
    binaries::BinaryHash,
    child::{ChildExit, Sig},
    forms::SpawnForm,
    lines::{ChildLine, Stream},
    privileged::{ChildHandle, Code, PrivError},
    reap::PID_SUFFIX,
    uids::{GiveTarget, Owner, Slot},
};

/// The paths of one start.
struct Paths {
    /// `run/<name>/`.
    shard_run: PathBuf,
    /// `run/<name>/<generation>/`.
    run: PathBuf,
    /// `run/<name>/<generation>.pid`.
    pid_file: PathBuf,
    /// `shards/<name>/`.
    dirs: PathBuf,
}

impl Paths {
    fn of(root: &Path, name: &str, generation: u64) -> Paths {
        let shard_run = root.join("run").join(name);
        Paths {
            run: shard_run.join(generation.to_string()),
            pid_file: shard_run.join(format!("{generation}{PID_SUFFIX}")),
            shard_run,
            dirs: root.join("shards").join(name),
        }
    }
}

/// What the start reserved in the table: the name, the generation and the slot.
struct Reserved {
    name: String,
    generation: u64,
    slot: Option<Slot>,
    ended: watch::Receiver<Option<ShardExit>>,
}

/// The time on the timer, as an `i64` of ms, plus `length`.
fn after(inner: &Inner, length: Duration) -> i64 {
    inner.timer.now_ms().saturating_add(i64::try_from(length.as_millis()).unwrap_or(i64::MAX))
}

/// Reserves a name, a generation and (in `Helper` mode) the lowest free slot for a shard of `key`.
fn reserve(inner: &Inner, key: &ShardKey) -> Result<Reserved, SuperviseError> {
    let now = inner.timer.now_ms();
    let mut state = lock(&inner.state);
    if state.closed {
        return Err(SuperviseError::Stopping);
    }
    if let Some(until) = state.backing_off.get(key).copied().filter(|until| *until > now) {
        let left = u64::try_from(until.saturating_sub(now)).unwrap_or(0);
        return Err(SuperviseError::BackOff { retry_after: Duration::from_millis(left) });
    }
    if state.live.len() >= inner.max {
        return Err(SuperviseError::Full(inner.max));
    }
    let hex = key.hex12();
    let name =
        (1..=MAX_NUMBER).map(|n| format!("shard-{hex}-{n}")).find(|name| !state.live.contains_key(name)).ok_or(SuperviseError::NoName)?;
    let slot = match state.slots.as_mut() {
        Some(slots) => Some(slots.take(now).ok_or(SuperviseError::NoSlot)?),
        None => None,
    };
    let generation = state.next_generation;
    state.next_generation = generation.saturating_add(1);
    let (sender, ended) = watch::channel(None);
    state.live.insert(
        name.clone(),
        Live { key: key.clone(), generation, slot, child: None, epoch: 0, stopping: false, ending: false, ended: sender },
    );
    Ok(Reserved { name, generation, slot, ended })
}

/// Makes the directory `path` with the mode `mode` (the mode is set again: the umask can take bits).
fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    std::fs::DirBuilder::new().mode(mode).create(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Removes the directory `path` with each entry below it; an absent one is no error.
fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the file `path`; an absent one is no error.
fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The directories of a start: `run/<name>/` (0711 in `Helper` mode, so the shard's uid can pass; else 0700),
/// `run/<name>/<generation>/` (0700) and `shards/<name>/{home,tmp}` (0700). A `shards/<name>/` of an earlier start is
/// deleted first (in `Helper` mode it is given back to the router's uid before).
async fn make_dirs(inner: &Inner, name: &str, paths: &Paths) -> Result<(), SuperviseError> {
    let dirs_error = |path: &Path| {
        let (name, path) = (name.to_string(), path.to_path_buf());
        move |source| SuperviseError::Dirs { name, path, source }
    };
    if inner.helper_mode && std::fs::symlink_metadata(&paths.dirs).is_ok() {
        inner
            .privileged
            .give(GiveTarget::ShardDirs(name.to_string()), Owner::Router)
            .await
            .map_err(|source| SuperviseError::Privileged { name: name.to_string(), source })?;
    }
    let (shard_run, run, dirs) = (paths.shard_run.clone(), paths.run.clone(), paths.dirs.clone());
    let helper_mode = inner.helper_mode;
    let made = ferrobase_spawn::spawn_blocking(move || -> Result<(), (PathBuf, io::Error)> {
        if std::fs::symlink_metadata(&shard_run).is_err() {
            make_dir(&shard_run, if helper_mode { 0o711 } else { 0o700 }).map_err(|error| (shard_run.clone(), error))?;
        }
        make_dir(&run, 0o700).map_err(|error| (run.clone(), error))?;
        remove_tree(&dirs).map_err(|error| (dirs.clone(), error))?;
        for dir in [dirs.clone(), dirs.join("home"), dirs.join("tmp")] {
            make_dir(&dir, 0o700).map_err(|error| (dir.clone(), error))?;
        }
        Ok(())
    })
    .await;
    match made {
        Ok(Ok(())) => Ok(()),
        Ok(Err((path, source))) => Err(dirs_error(&path)(source)),
        Err(error) => Err(dirs_error(&paths.run)(io::Error::other(error.to_string()))),
    }
}

/// Writes the pid file of a shard (ruling 45): a temp file in `run/<name>/` (0600), then a rename. The file holds the
/// pid and, when the system gives it, the start time of the process: the reap knows a shard that does not answer by it.
async fn write_pid_file(pid_file: &Path, pid: u32) -> io::Result<()> {
    let target = pid_file.to_path_buf();
    let written = ferrobase_spawn::spawn_blocking(move || {
        use std::io::Write as _;
        let temp = target.with_extension("pid.tmp");
        let mut file = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&temp)?;
        let text = match crate::reap::start_time(pid) {
            Some(start) => format!("{pid} {start}"),
            None => pid.to_string(),
        };
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, &target)
    })
    .await;
    written.unwrap_or_else(|error| Err(io::Error::other(error.to_string())))
}

/// The `--set` of a shard (ruling 16): the keys of `shards.set`, `shard.maxOrgs` = `cap`, and `shard.memoryMb` = 90% of
/// `shards.memoryMb` when it is set (ruling 17).
fn shard_set(inner: &Inner, cap: usize) -> std::collections::BTreeMap<String, String> {
    let mut set = inner.set.clone();
    set.insert("shard.maxOrgs".to_string(), cap.to_string());
    if let Some(memory) = inner.shard_memory_mb {
        set.insert("shard.memoryMb".to_string(), memory.to_string());
    }
    set
}

/// Gives the directories of a start to the slot (or, in `Direct` mode, checks them with the router's own uid), and
/// spawns the shard. The slot holds `shards/<name>/` from before its give.
async fn give_and_spawn(
    inner: &Inner,
    name: &str,
    generation: u64,
    slot: Option<Slot>,
    cap: usize,
    file: Option<&BinaryHash>,
) -> Result<ChildHandle, PrivError> {
    #[cfg(feature = "test-support")]
    {
        let gate = inner.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(super::Gate { reached, open }) = gate {
            let _ = reached.send(());
            let _ = open.await;
        }
    }
    let to = slot.map_or(Owner::Router, Slot::owner);
    if let (Some(slot), Some(slots)) = (slot, lock(&inner.state).slots.as_mut()) {
        slots.lend(slot);
    }
    inner.privileged.give(GiveTarget::ShardDirs(name.to_string()), to).await?;
    inner.privileged.give(GiveTarget::RunDir(name.to_string(), generation), to).await?;
    let form = SpawnForm::Shard {
        name: name.to_string(),
        generation,
        slot: slot.map(|slot| slot.0),
        set: shard_set(inner, cap),
        sentry_dsn: inner.sentry_dsn.clone(),
        limits: inner.limits,
        binary: file.cloned(),
    };
    #[cfg(feature = "test-support")]
    inner.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(form.clone());
    inner.privileged.spawn(form).await
}

/// Gives the directories of a start that did not spawn back to the router's uid (in `Helper` mode): true when both went
/// back, and the slot no longer holds them; false (with one `error` line) when one did not: the slot stays taken.
async fn give_back(inner: &Inner, name: &str, generation: u64, slot: Slot) -> bool {
    let back = async {
        inner.privileged.give(GiveTarget::RunDir(name.to_string(), generation), Owner::Router).await?;
        inner.privileged.give(GiveTarget::ShardDirs(name.to_string()), Owner::Router).await
    };
    match back.await {
        Ok(_) => {
            if let Some(slots) = lock(&inner.state).slots.as_mut() {
                slots.returned(slot);
            }
            true
        }
        Err(error) => {
            tracing::error!(shard = %name, slot = slot.0, error = %error, "the directories of a start cannot be given back; the slot stays taken");
            false
        }
    }
}

/// Deletes the generation directory, `shards/<name>/` and the pid file, each when given.
async fn delete(run: Option<&Path>, dirs: Option<&Path>, pid_file: Option<&Path>) {
    let paths: Vec<(PathBuf, bool)> = [(run, true), (pid_file, false), (dirs, true)]
        .into_iter()
        .filter_map(|(path, tree)| path.map(|path| (path.to_path_buf(), tree)))
        .collect();
    let deleted = ferrobase_spawn::spawn_blocking(move || {
        for (path, tree) in &paths {
            if *tree { remove_tree(path)? } else { remove_file(path)? }
        }
        Ok::<(), io::Error>(())
    })
    .await;
    if !matches!(deleted, Ok(Ok(()))) {
        tracing::warn!("the directories of a shard cannot be deleted");
    }
}

/// Ends a reservation that has no live process: its slot ends its run (it is free when it holds no directory) and the
/// table entry goes.
fn drop_reservation(inner: &Inner, name: &str, slot: Option<Slot>) {
    let mut state = lock(&inner.state);
    if let (Some(slot), Some(slots)) = (slot, state.slots.as_mut()) {
        slots.ended(slot);
    }
    state.live.remove(name);
    drop(state);
    inner.emptied.notify_waiters();
}

/// The start of a shard: the reservation, the directories, the gives and the spawn, the pid file, and the ready line.
/// A slot that the helper calls `busy` rests ([`BUSY_REST`]) and the start takes the next free slot: each slot is tried
/// at most once, so a range of busy slots ends in [`SuperviseError::NoSlot`], with no loop that does not end.
pub(super) async fn start(
    inner: &std::sync::Arc<Inner>,
    key: &ShardKey,
    cap: usize,
    file: Option<BinaryHash>,
) -> Result<ShardHandle, SuperviseError> {
    let Reserved { name, generation, mut slot, ended } = reserve(inner, key)?;
    let paths = Paths::of(&inner.root, &name, generation);
    let dirs_made = make_dirs(inner, &name, &paths).await;
    if let Err(error) = dirs_made {
        delete(Some(&paths.run), Some(&paths.dirs), None).await;
        drop_reservation(inner, &name, slot);
        return Err(error);
    }
    let handle = loop {
        let error = match give_and_spawn(inner, &name, generation, slot, cap, file.as_ref()).await {
            Ok(handle) => break handle,
            Err(error) => error,
        };
        let returned = match slot {
            Some(held) => give_back(inner, &name, generation, held).await,
            None => true,
        };
        if returned {
            delete(Some(&paths.run), Some(&paths.dirs), None).await;
        }
        let busy = match (&error, slot) {
            (PrivError::Code(Code::Busy), Some(busy)) if returned => busy,
            _ => {
                drop_reservation(inner, &name, slot);
                return Err(SuperviseError::Privileged { name, source: error });
            }
        };
        // The helper holds this slot (a quarantined slot of an earlier child that did not end in time).
        tracing::warn!(shard = %name, slot = busy.0, "the root helper says that a free slot is busy; the start takes another slot");
        let rest_until = after(inner, BUSY_REST);
        let next = {
            let mut state = lock(&inner.state);
            let next = state.slots.as_mut().and_then(|slots| {
                slots.rest(busy, rest_until);
                slots.take(inner.timer.now_ms())
            });
            if let Some(entry) = state.live.get_mut(&name) {
                entry.slot = next;
            }
            next
        };
        let Some(next) = next else {
            drop_reservation(inner, &name, None);
            return Err(SuperviseError::NoSlot);
        };
        slot = Some(next);
        if let Err(error) = make_dirs(inner, &name, &paths).await {
            delete(Some(&paths.run), Some(&paths.dirs), None).await;
            drop_reservation(inner, &name, slot);
            return Err(error);
        }
    };
    let ChildHandle { id: child, pid, lines, exit, epoch } = handle;
    // Under the same lock as `stop_all`: either the stop sees the child, or the start sees the stop.
    let stop = {
        let mut state = lock(&inner.state);
        let killing = state.killing;
        state.live.get_mut(&name).and_then(|entry| {
            entry.child = Some(child);
            entry.epoch = epoch;
            entry.stopping.then_some(if killing { Sig::Kill } else { Sig::Term })
        })
    };
    // The pid file before the watcher: the watcher removes it at the exit.
    let pid_written = write_pid_file(&paths.pid_file, pid).await;
    let (ready_tx, ready_rx) = oneshot::channel();
    ferrobase_spawn::spawn(watch_shard(std::sync::Arc::clone(inner), name.clone(), lines, exit, ready_tx));
    if let Some(signal) = stop {
        if let Err(error) = inner.privileged.signal(child, signal).await {
            tracing::info!(shard = %name, error = %error, "the signal of a stop did not go out: the shard ended");
        }
        return Err(SuperviseError::Stopping);
    }
    let (config, http, listen) = socket_paths(&paths.run);
    let handle = ShardHandle { name: name.clone(), key: key.clone(), generation, config, http, listen, pid, child, slot, cap, ended };
    let failure = match pid_written {
        Err(source) => Some(SuperviseError::Dirs { name: name.clone(), path: paths.pid_file.clone(), source }),
        Ok(()) => wait_ready(inner, &handle, ready_rx).await.err(),
    };
    let Some(failure) = failure else {
        #[cfg(feature = "test-support")]
        {
            let hook = inner.on_ready.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if let Some(hook) = hook {
                hook(&handle);
            }
        }
        return Ok(handle);
    };
    if !matches!(failure, SuperviseError::Ended(_)) {
        if let Err(error) = inner.privileged.signal(child, Sig::Kill).await {
            tracing::info!(shard = %name, error = %error, "the kill of a shard with no good ready line did not go out: it ended");
        }
        let _ = handle.ended().await;
    }
    Err(failure)
}

/// The wait for the ready line: the first stdout line must be a [`Ready`] that names the three paths of `handle`.
async fn wait_ready(inner: &Inner, handle: &ShardHandle, ready: oneshot::Receiver<String>) -> Result<(), SuperviseError> {
    let name = handle.name.clone();
    let wait = inner.timer.sleep(READY_WAIT);
    let line = tokio::select! {
        line = ready => line,
        () = wait => return Err(SuperviseError::NoReady { name }),
    };
    let Ok(line) = line else {
        return Err(SuperviseError::Ended(Box::new(handle.ended().await)));
    };
    let good = ferrobase_json::from_str::<Ready>(&line).is_ok_and(|ready| {
        ready.event == READY_EVENT
            && ready.config_socket == handle.config
            && ready.http_socket == handle.http
            && ready.listen_socket == handle.listen
    });
    if good { Ok(()) } else { Err(SuperviseError::BadReady { name }) }
}

/// The task of one shard: the first stdout line goes to the start as its ready line; each other line goes to the log;
/// after the last line, the exit.
async fn watch_shard(
    inner: std::sync::Arc<Inner>,
    name: String,
    mut lines: mpsc::Receiver<ChildLine>,
    exit: oneshot::Receiver<ChildExit>,
    ready: oneshot::Sender<String>,
) {
    let mut ready = Some(ready);
    while let Some(line) = lines.recv().await {
        match (&line, ready.take()) {
            (ChildLine::Line { stream: Stream::Stdout, text }, Some(sender)) => {
                let _ = sender.send(text.clone());
            }
            (_, waiting) => {
                ready = waiting;
                logs::output(&name, &line);
            }
        }
    }
    drop(ready);
    let exit = exit.await.ok();
    finish(&inner, &name, exit).await;
}

/// The back-off of `key` after a crash at `now`: 1 s, doubled for each other crash of the key in the window, at most
/// 60 s.
fn record_crash(inner: &Inner, key: &ShardKey) -> Duration {
    let now = inner.timer.now_ms();
    let window = i64::try_from(CRASH_WINDOW.as_millis()).unwrap_or(i64::MAX);
    let mut state = lock(&inner.state);
    let crashes = state.crashes.entry(key.clone()).or_default();
    crashes.retain(|at| now.saturating_sub(*at) < window);
    crashes.push(now);
    let doublings = u32::try_from(crashes.len().saturating_sub(1)).unwrap_or(u32::MAX).min(16);
    let back_off = BACK_OFF_FIRST.saturating_mul(1 << doublings).min(BACK_OFF_MOST);
    let until = now.saturating_add(i64::try_from(back_off.as_millis()).unwrap_or(i64::MAX));
    state.backing_off.insert(key.clone(), until);
    back_off
}

/// The end of a shard: the directories go back and are deleted, the slot is freed, the entry goes, and the exit goes
/// out. With no exit (the connection to the helper ended, ruling 40) the slot stays taken and the directories stay.
async fn finish(inner: &Inner, name: &str, exit: Option<ChildExit>) {
    #[cfg(feature = "test-support")]
    if exit.is_none() {
        let gate = inner.lost_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        // The test never closes the gate; a closed gate lets the end go on.
        if let Some(gate) = gate
            && let Ok(permit) = gate.acquire().await
        {
            permit.forget();
        }
    }
    // From here no directory goes to the slot ([`super::Shards::lend_slot`]): the release below can free it.
    let Some((key, generation, slot, stopping, epoch)) = lock(&inner.state).live.get_mut(name).map(|live| {
        live.ending = true;
        (live.key.clone(), live.generation, live.slot, live.stopping, live.epoch)
    }) else {
        return;
    };
    let paths = Paths::of(&inner.root, name, generation);
    let crashed = !stopping;
    let back_off = crashed.then(|| record_crash(inner, &key));
    let (code, signal) = exit.map_or((None, None), |exit| (exit.code, exit.signal));
    if crashed {
        tracing::error!(shard = %name, code, signal, meaning = logs::meaning(code), "a shard ended by itself");
    }
    // The root helper is lost (ruling 40): the directories go back after the next `Hello`
    // ([`super::Shards::recover_lost`]), and until then the slot stays taken. A recovery that ran before this end did
    // not see the shard: then they go back now. The check and the push are under the lock of the recovery's take.
    let wait = exit.is_none() && {
        let mut state = lock(&inner.state);
        let wait = state.recovered_epoch <= epoch;
        if wait {
            state.lost.push(LostShard { name: name.to_string(), generation, slot });
        }
        wait
    };
    if wait {
        tracing::error!(shard = %name, "the connection of a shard to the root helper ended with no exit; its slot stays taken");
    } else {
        release(inner, name, generation, &paths, slot).await;
    }
    let ended = ShardExit { name: name.to_string(), key, generation, code, signal, crashed, lost: exit.is_none(), back_off };
    let sender = lock(&inner.state).live.remove(name).map(|live| live.ended);
    if let Some(sender) = sender {
        sender.send_replace(Some(ended.clone()));
    }
    let _ = inner.exits.send(ended);
    inner.emptied.notify_waiters();
}

/// The end steps of a shard that ended with no exit, after the next `Hello` of the root helper (ruling 40): its
/// directories go back and its slot is free, as at [`finish`] with an exit.
pub(super) async fn recover(inner: &Inner, lost: &LostShard) {
    let paths = Paths::of(&inner.root, &lost.name, lost.generation);
    release(inner, &lost.name, lost.generation, &paths, lost.slot).await;
}

/// Gives the directories of an ended shard back and deletes them with its pid file, then frees its slot (checklist 8).
/// The give of the generation directory removes the sockets that a crashed shard left (ruling R-4-1). A directory that
/// cannot be given back stays (the reap of the next start removes the generation directory) and keeps the slot taken.
///
/// A give that the loss of the root helper cut (ruling 40) puts the shard in the lost list: its directories go back
/// after the next `Hello` ([`super::Shards::recover_lost`]). When a recovery ran after the try began, the try runs
/// again at once: that recovery did not see the shard.
async fn release(inner: &Inner, name: &str, generation: u64, paths: &Paths, slot: Option<Slot>) {
    let Some(slot) = slot else {
        delete(Some(&paths.run), Some(&paths.dirs), Some(&paths.pid_file)).await;
        return;
    };
    loop {
        let epoch = inner.privileged.epoch();
        if release_slot(inner, name, generation, paths, slot).await {
            return;
        }
        let mut state = lock(&inner.state);
        if state.recovered_epoch <= epoch {
            tracing::error!(shard = %name, slot = slot.0, "the root helper was lost while the directories of an ended shard went back; they go back after its next Hello");
            state.lost.push(LostShard { name: name.to_string(), generation, slot: Some(slot) });
            return;
        }
    }
}

/// One try of [`release`]. False when a give failed with the loss of the root helper; the slot stays taken then.
async fn release_slot(inner: &Inner, name: &str, generation: u64, paths: &Paths, slot: Slot) -> bool {
    // After the loss of the root helper, the reap of the new helper can have removed the generation directory: then
    // nothing of it is left with the slot's uid.
    let removed = matches!(std::fs::symlink_metadata(&paths.run), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    let run_back = if removed {
        Ok(())
    } else {
        inner.privileged.give(GiveTarget::RunDir(name.to_string(), generation), Owner::Router).await.map(|_| ())
    };
    let dirs_back = match &run_back {
        Err(PrivError::Lost(why)) => Err(PrivError::Lost(why.clone())),
        Err(error) => {
            tracing::error!(shard = %name, slot = slot.0, error = %error, "the socket directory of an ended shard cannot be given back; the slot stays taken");
            inner.privileged.give(GiveTarget::ShardDirs(name.to_string()), Owner::Router).await
        }
        Ok(()) => {
            delete(Some(&paths.run), None, Some(&paths.pid_file)).await;
            inner.privileged.give(GiveTarget::ShardDirs(name.to_string()), Owner::Router).await
        }
    };
    match &dirs_back {
        Ok(_) => delete(None, Some(&paths.dirs), None).await,
        Err(PrivError::Lost(_)) => {}
        Err(error) => {
            tracing::error!(shard = %name, slot = slot.0, error = %error, "the directories of an ended shard cannot be given back; the slot stays taken");
        }
    }
    let mut state = lock(&inner.state);
    if let Some(slots) = state.slots.as_mut() {
        // The slot is free only when each of its directories went back.
        if run_back.is_ok() && dirs_back.is_ok() {
            slots.returned(slot);
        }
        slots.ended(slot);
    }
    !matches!(dirs_back, Err(PrivError::Lost(_)))
}
