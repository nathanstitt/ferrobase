mod debounced;
mod event_map;
mod immediate;
mod noop;

use std::{path::Path, sync::Arc};

use notify::{Event, RecursiveMode, TargetMode, WatchMode, Watcher};
use notify_debouncer_full::{RecommendedCache, new_debouncer_opt};
use rolldown_error::{BuildResult, ResultExt};

use crate::{FsEventHandler, FsWatcherConfig, filter::IgnoreFilter};

pub trait WatcherBackend: Send {
  fn paths_mut(&mut self) -> Box<dyn PathsMut + '_>;
}

pub trait PathsMut {
  fn add(&mut self, path: &Path) -> BuildResult<()>;

  fn commit(self: Box<Self>) -> BuildResult<()>;
}

pub fn create_backend<F: FsEventHandler>(
  event_handler: F,
  config: &FsWatcherConfig,
  filter: Option<Arc<IgnoreFilter>>,
) -> BuildResult<Box<dyn WatcherBackend>> {
  if !config.enabled {
    return Ok(Box::new(noop::NoopWatcher));
  }

  let notify_config = config.to_notify_config(filter.clone());
  Ok(match (config.use_polling, config.use_debounce) {
    (true, false) => Box::new(immediate::NotifyWatcher(
      ::notify::PollWatcher::new(
        NotifyEventHandlerAdapter { handler: event_handler, filter },
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
    (true, true) => Box::new(debounced::DebouncedNotifyWatcher(
      new_debouncer_opt::<_, ::notify::PollWatcher, RecommendedCache>(
        config.debounce_delay_duration(),
        config.debounce_tick_rate(),
        NotifyEventHandlerAdapter { handler: event_handler, filter },
        RecommendedCache::new(),
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
    (false, false) => Box::new(immediate::NotifyWatcher(
      ::notify::RecommendedWatcher::new(
        NotifyEventHandlerAdapter { handler: event_handler, filter },
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
    (false, true) => Box::new(debounced::DebouncedNotifyWatcher(
      new_debouncer_opt::<_, ::notify::RecommendedWatcher, RecommendedCache>(
        config.debounce_delay_duration(),
        config.debounce_tick_rate(),
        NotifyEventHandlerAdapter { handler: event_handler, filter },
        RecommendedCache::new(),
        notify_config,
      )
      .map_err_to_unhandleable()?,
    )),
  })
}

struct NotifyPathsMutAdapter<'me>(Box<dyn ::notify::PathsMut + 'me>);

impl<'me> NotifyPathsMutAdapter<'me> {
  pub(super) fn new(paths_mut: Box<dyn ::notify::PathsMut + 'me>) -> Self {
    Self(paths_mut)
  }
}

impl PathsMut for NotifyPathsMutAdapter<'_> {
  fn add(&mut self, path: &Path) -> BuildResult<()> {
    self
      .0
      .add(
        path,
        WatchMode { recursive_mode: RecursiveMode::Recursive, target_mode: TargetMode::TrackPath },
      )
      .map_err_to_unhandleable()
      .map_err(Into::into)
  }

  fn commit(self: Box<Self>) -> BuildResult<()> {
    self.0.commit().map_err_to_unhandleable().map_err(Into::into)
  }
}

struct NotifyEventHandlerAdapter<T> {
  handler: T,
  filter: Option<Arc<IgnoreFilter>>,
}

impl<T: FsEventHandler> NotifyEventHandlerAdapter<T> {
  fn deliver(&mut self, notify_events: impl IntoIterator<Item = Event>) {
    let mut events = Vec::new();
    // ferrobase patch (lost events): the paths of each rescan of the batch; `map_notify_event` would drop a rescan
    // (its last arm).
    let mut rescans = Vec::new();
    // ferrobase patch (a rescan with no path): inotify gives the overflow of its queue as a rescan with no path, so
    // whether a rescan came is its own fact, not "a path came".
    let mut rescan = false;
    for notify_event in notify_events {
      if notify_event.need_rescan() {
        rescan = true;
        rescans.extend(notify_event.paths);
        continue;
      }
      event_map::map_notify_event(notify_event, self.filter.as_deref(), &mut events);
    }
    if !events.is_empty() {
      self.handler.handle_events(events);
    }
    // ferrobase patch (rescan last): the debouncer puts a rescan first in its batch, also when the other events of
    // the batch happened before it. So the rescan goes to the handler after them, as one call: the walk of the
    // handler then sees the state after every event of the batch, and no older event changes what it found.
    if rescan {
      self.handler.handle_rescan(rescans);
    }
  }
}

/// ferrobase patch (rescan last): the tests of the order of `deliver`.
#[cfg(test)]
mod ferrobase_tests {
  use std::path::PathBuf;

  use notify::{
    Event, EventKind,
    event::{Flag, RemoveKind},
  };

  use super::NotifyEventHandlerAdapter;
  use crate::{FsEvent, FsEventHandler};

  /// What the handler got, in order.
  #[derive(Debug, PartialEq, Eq)]
  enum Call {
    Events(Vec<FsEvent>),
    Rescan(Vec<PathBuf>),
  }

  struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<Call>>>);

  impl FsEventHandler for Recorder {
    fn handle_events(&mut self, events: Vec<FsEvent>) {
      self.0.lock().unwrap().push(Call::Events(events));
    }

    fn handle_rescan(&mut self, paths: Vec<PathBuf>) {
      self.0.lock().unwrap().push(Call::Rescan(paths));
    }
  }

  fn rescan(path: &str) -> Event {
    Event::new(EventKind::Other).set_flag(Flag::Rescan).add_path(PathBuf::from(path))
  }

  /// The debouncer puts a rescan first in its batch (`event_queues.rs`, `debounced_events`), also when the events
  /// after it happened before it. The handler applies the events first and walks last, so that an event that is older
  /// than the walk never changes what the walk found.
  #[test]
  fn a_rescan_goes_to_the_handler_after_the_events_of_its_batch() {
    let calls = std::sync::Arc::default();
    let mut adapter =
      NotifyEventHandlerAdapter { handler: Recorder(std::sync::Arc::clone(&calls)), filter: None };
    let removed = |path: &str| Event::new(EventKind::Remove(RemoveKind::File)).add_path(PathBuf::from(path));
    adapter.deliver([rescan("/r"), removed("/r/a"), rescan("/s"), removed("/r/b")]);
    let delete = |path: &str| FsEvent::new(PathBuf::from(path), rolldown_common::WatcherChangeKind::Delete);
    assert_eq!(
      *calls.lock().unwrap(),
      vec![
        Call::Events(vec![delete("/r/a"), delete("/r/b")]),
        Call::Rescan(vec![PathBuf::from("/r"), PathBuf::from("/s")]),
      ]
    );
  }

  /// ferrobase patch (a rescan with no path): inotify gives the overflow of its queue as a rescan with no path. It is a
  /// rescan all the same: the handler gets it.
  #[test]
  fn a_rescan_with_no_path_goes_to_the_handler() {
    let calls = std::sync::Arc::default();
    let mut adapter =
      NotifyEventHandlerAdapter { handler: Recorder(std::sync::Arc::clone(&calls)), filter: None };
    adapter.deliver([Event::new(EventKind::Other).set_flag(Flag::Rescan)]);
    assert_eq!(*calls.lock().unwrap(), vec![Call::Rescan(Vec::new())]);
  }
}
