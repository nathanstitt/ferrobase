use std::path::PathBuf;

use rolldown_common::WatcherChangeKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEvent {
  pub path: PathBuf,
  pub kind: WatcherChangeKind,
}

impl FsEvent {
  pub fn new(path: PathBuf, kind: WatcherChangeKind) -> Self {
    Self { path, kind }
  }
}

pub trait FsEventHandler: Send + 'static {
  /// Never called with an empty batch.
  fn handle_events(&mut self, events: Vec<FsEvent>);

  /// ferrobase patch (lost events): the backend lost events below `paths` (FSEvents `MustScanSubDirs` with
  /// `UserDropped` or `KernelDropped` in a burst, an inotify queue overflow). No event names the files that changed
  /// there, so the handler must compare them with what it knows. Upstream drops this event (`event_map.rs`, the last
  /// arm of `map_notify_event`). The default does nothing, as upstream.
  fn handle_rescan(&mut self, paths: Vec<PathBuf>) {
    let _ = paths;
  }
}
