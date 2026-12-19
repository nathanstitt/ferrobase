//! An in-memory `GuardedFileSystem<String>`. The credentials are the user name of the Basic header. Every call records the
//! user it got (test d), and `MemFile::write_bytes` records the size of each chunk it got (test b).

use std::{
    collections::{BTreeMap, HashMap},
    io::SeekFrom,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use bytes::{Buf, Bytes};
use dav_server::{
    davpath::DavPath,
    fs::{
        DavDirEntry, DavFile, DavMetaData, DavProp, FsError, FsFuture, FsResult, FsStream, GuardedFileSystem, OpenOptions,
        ReadDirMeta,
    },
};
use futures_util::{FutureExt, stream};
use http::StatusCode;

/// The counters of the spike.
#[derive(Default, Debug)]
pub struct Stats {
    pub chunks: AtomicU64,
    pub bytes: AtomicU64,
    pub max_chunk: AtomicU64,
    pub buf_writes: AtomicU64,
    /// `operation:user` -> number of calls.
    calls: Mutex<BTreeMap<String, u64>>,
}

impl Stats {
    fn call(&self, operation: &str, user: &str) {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        *calls.entry(format!("{operation}:{user}")).or_default() += 1;
    }

    pub fn report(&self) -> String {
        let calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let mut text = format!(
            "chunks={} bytes={} max_chunk={} buf_writes={}\n",
            self.chunks.load(Ordering::SeqCst),
            self.bytes.load(Ordering::SeqCst),
            self.max_chunk.load(Ordering::SeqCst),
            self.buf_writes.load(Ordering::SeqCst)
        );
        for (key, count) in calls.iter() {
            text.push_str(&format!("{key}={count}\n"));
        }
        text
    }
}

#[derive(Clone, Debug)]
struct Node {
    dir: bool,
    data: Vec<u8>,
    modified: SystemTime,
    props: Vec<DavProp>,
}

impl Node {
    fn dir() -> Node {
        Node { dir: true, data: Vec::new(), modified: SystemTime::now(), props: Vec::new() }
    }

    fn file() -> Node {
        Node { dir: false, ..Node::dir() }
    }
}

type Tree = Arc<Mutex<HashMap<String, Node>>>;

#[derive(Clone)]
pub struct MemoryFs {
    tree: Tree,
    stats: Arc<Stats>,
}

impl MemoryFs {
    pub fn new(stats: Arc<Stats>) -> MemoryFs {
        let mut map = HashMap::new();
        map.insert("/".to_string(), Node::dir());
        MemoryFs { tree: Arc::new(Mutex::new(map)), stats }
    }

    fn with<T>(&self, work: impl FnOnce(&mut HashMap<String, Node>) -> FsResult<T>) -> FsResult<T> {
        let mut tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        work(&mut tree)
    }
}

fn key(path: &DavPath) -> String {
    let text = String::from_utf8_lossy(path.as_bytes()).to_string();
    if text.len() > 1 { text.trim_end_matches('/').to_string() } else { "/".to_string() }
}

fn parent_of(key: &str) -> String {
    match key.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(at) => key[..at].to_string(),
    }
}

#[derive(Clone, Debug)]
struct Meta(Node);

impl DavMetaData for Meta {
    fn len(&self) -> u64 {
        self.0.data.len() as u64
    }
    fn modified(&self) -> FsResult<SystemTime> {
        Ok(self.0.modified)
    }
    fn is_dir(&self) -> bool {
        self.0.dir
    }
    fn is_symlink(&self) -> bool {
        false
    }
}

struct Entry {
    name: String,
    meta: Meta,
}

impl DavDirEntry for Entry {
    fn name(&self) -> Vec<u8> {
        self.name.clone().into_bytes()
    }
    fn metadata(&self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta = self.meta.clone();
        async move { Ok(Box::new(meta) as Box<dyn DavMetaData>) }.boxed()
    }
}

#[derive(Debug)]
struct MemFile {
    tree: Tree,
    stats: Arc<Stats>,
    key: String,
    position: u64,
}

impl MemFile {
    fn write_at(&mut self, bytes: &[u8]) -> FsResult<()> {
        let mut tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        let node = tree.get_mut(&self.key).ok_or(FsError::NotFound)?;
        let start = self.position as usize;
        if node.data.len() < start + bytes.len() {
            node.data.resize(start + bytes.len(), 0);
        }
        node.data[start..start + bytes.len()].copy_from_slice(bytes);
        node.modified = SystemTime::now();
        self.position += bytes.len() as u64;
        Ok(())
    }
}

impl DavFile for MemFile {
    fn metadata(&mut self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let found = self.tree.lock().unwrap_or_else(PoisonError::into_inner).get(&self.key).cloned();
        async move { found.map(|node| Box::new(Meta(node)) as Box<dyn DavMetaData>).ok_or(FsError::NotFound) }.boxed()
    }
    fn write_buf(&mut self, mut buf: Box<dyn Buf + Send>) -> FsFuture<'_, ()> {
        self.stats.buf_writes.fetch_add(1, Ordering::SeqCst);
        let bytes = buf.copy_to_bytes(buf.remaining());
        self.write_bytes(bytes)
    }
    fn write_bytes(&mut self, buf: Bytes) -> FsFuture<'_, ()> {
        // Test (b): the size of each chunk that the handler gives.
        let size = buf.len() as u64;
        self.stats.chunks.fetch_add(1, Ordering::SeqCst);
        self.stats.bytes.fetch_add(size, Ordering::SeqCst);
        self.stats.max_chunk.fetch_max(size, Ordering::SeqCst);
        let done = self.write_at(&buf);
        async move { done }.boxed()
    }
    fn read_bytes(&mut self, count: usize) -> FsFuture<'_, Bytes> {
        let tree = self.tree.lock().unwrap_or_else(PoisonError::into_inner);
        let slice = tree
            .get(&self.key)
            .map(|node| {
                let start = (self.position as usize).min(node.data.len());
                let end = (start + count).min(node.data.len());
                Bytes::copy_from_slice(&node.data[start..end])
            })
            .ok_or(FsError::NotFound);
        drop(tree);
        if let Ok(bytes) = &slice {
            self.position += bytes.len() as u64;
        }
        async move { slice }.boxed()
    }
    fn seek(&mut self, pos: SeekFrom) -> FsFuture<'_, u64> {
        if let SeekFrom::Start(at) = pos {
            self.position = at;
        }
        let at = self.position;
        async move { Ok(at) }.boxed()
    }
    fn flush(&mut self) -> FsFuture<'_, ()> {
        async move { Ok(()) }.boxed()
    }
}

impl GuardedFileSystem<String> for MemoryFs {
    fn open<'a>(&'a self, path: &'a DavPath, options: OpenOptions, user: &'a String) -> FsFuture<'a, Box<dyn DavFile>> {
        self.stats.call("open", user);
        let key = key(path);
        let result = self.with(|tree| {
            let exists = tree.contains_key(&key);
            if options.create_new && exists {
                return Err(FsError::Exists);
            }
            if !exists {
                if !options.create || !tree.contains_key(&parent_of(&key)) {
                    return Err(FsError::NotFound);
                }
                tree.insert(key.clone(), Node::file());
            } else if options.truncate
                && let Some(node) = tree.get_mut(&key)
            {
                node.data.clear();
            }
            Ok(())
        });
        let file = MemFile { tree: self.tree.clone(), stats: self.stats.clone(), key, position: 0 };
        async move { result.map(|()| Box::new(file) as Box<dyn DavFile>) }.boxed()
    }

    fn read_dir<'a>(
        &'a self,
        path: &'a DavPath,
        _meta: ReadDirMeta,
        user: &'a String,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        self.stats.call("read_dir", user);
        let key = key(path);
        let result = self.with(|tree| {
            if !tree.get(&key).is_some_and(|node| node.dir) {
                return Err(FsError::NotFound);
            }
            let mut entries = Vec::new();
            for (child, node) in tree.iter() {
                if child != "/" && parent_of(child) == key {
                    let name = child.rsplit('/').next().unwrap_or_default().to_string();
                    entries.push(Ok(Box::new(Entry { name, meta: Meta(node.clone()) }) as Box<dyn DavDirEntry>));
                }
            }
            Ok(entries)
        });
        async move { result.map(|entries| Box::pin(stream::iter(entries)) as FsStream<Box<dyn DavDirEntry>>) }.boxed()
    }

    fn metadata<'a>(&'a self, path: &'a DavPath, user: &'a String) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.stats.call("metadata", user);
        let key = key(path);
        let result = self.with(|tree| tree.get(&key).cloned().map(Meta).ok_or(FsError::NotFound));
        async move { result.map(|meta| Box::new(meta) as Box<dyn DavMetaData>) }.boxed()
    }

    fn symlink_metadata<'a>(&'a self, path: &'a DavPath, user: &'a String) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.metadata(path, user)
    }

    fn create_dir<'a>(&'a self, path: &'a DavPath, user: &'a String) -> FsFuture<'a, ()> {
        self.stats.call("create_dir", user);
        let key = key(path);
        let result = self.with(|tree| {
            if tree.contains_key(&key) {
                return Err(FsError::Exists);
            }
            if !tree.get(&parent_of(&key)).is_some_and(|node| node.dir) {
                return Err(FsError::NotFound);
            }
            tree.insert(key, Node::dir());
            Ok(())
        });
        async move { result }.boxed()
    }

    fn remove_dir<'a>(&'a self, path: &'a DavPath, user: &'a String) -> FsFuture<'a, ()> {
        self.stats.call("remove_dir", user);
        let key = key(path);
        let result = self.with(|tree| {
            if tree.keys().any(|other| other != &key && parent_of(other) == key) {
                return Err(FsError::Forbidden);
            }
            tree.remove(&key).map(|_| ()).ok_or(FsError::NotFound)
        });
        async move { result }.boxed()
    }

    fn remove_file<'a>(&'a self, path: &'a DavPath, user: &'a String) -> FsFuture<'a, ()> {
        self.stats.call("remove_file", user);
        let key = key(path);
        let result = self.with(|tree| tree.remove(&key).map(|_| ()).ok_or(FsError::NotFound));
        async move { result }.boxed()
    }

    fn rename<'a>(&'a self, from: &'a DavPath, to: &'a DavPath, user: &'a String) -> FsFuture<'a, ()> {
        self.stats.call("rename", user);
        let (from, to) = (key(from), key(to));
        let result = self.with(|tree| {
            let moved: Vec<String> =
                tree.keys().filter(|k| **k == from || k.starts_with(&format!("{from}/"))).cloned().collect();
            if moved.is_empty() || !tree.contains_key(&parent_of(&to)) {
                return Err(FsError::NotFound);
            }
            tree.retain(|k, _| *k != to && !k.starts_with(&format!("{to}/")));
            for old in moved {
                if let Some(node) = tree.remove(&old) {
                    tree.insert(format!("{to}{}", &old[from.len()..]), node);
                }
            }
            Ok(())
        });
        async move { result }.boxed()
    }

    fn copy<'a>(&'a self, from: &'a DavPath, to: &'a DavPath, user: &'a String) -> FsFuture<'a, ()> {
        self.stats.call("copy", user);
        let (from, to) = (key(from), key(to));
        let result = self.with(|tree| {
            let node = tree.get(&from).cloned().ok_or(FsError::NotFound)?;
            if !tree.contains_key(&parent_of(&to)) {
                return Err(FsError::NotFound);
            }
            tree.insert(to, node);
            Ok(())
        });
        async move { result }.boxed()
    }

    fn have_props<'a>(&'a self, _path: &'a DavPath, user: &'a String) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        self.stats.call("have_props", user);
        async move { true }.boxed()
    }

    fn patch_props<'a>(
        &'a self,
        path: &'a DavPath,
        patch: Vec<(bool, DavProp)>,
        user: &'a String,
    ) -> FsFuture<'a, Vec<(StatusCode, DavProp)>> {
        self.stats.call("patch_props", user);
        let key = key(path);
        let result = self.with(|tree| {
            let node = tree.get_mut(&key).ok_or(FsError::NotFound)?;
            let mut answers = Vec::new();
            for (set, prop) in patch {
                node.props.retain(|have| !(have.name == prop.name && have.namespace == prop.namespace));
                if set {
                    node.props.push(prop.clone());
                }
                answers.push((StatusCode::OK, DavProp { xml: None, ..prop }));
            }
            Ok(answers)
        });
        async move { result }.boxed()
    }

    fn get_props<'a>(&'a self, path: &'a DavPath, do_content: bool, user: &'a String) -> FsFuture<'a, Vec<DavProp>> {
        self.stats.call("get_props", user);
        let key = key(path);
        let result = self.with(|tree| {
            let node = tree.get(&key).ok_or(FsError::NotFound)?;
            Ok(node.props.iter().map(|prop| if do_content { prop.clone() } else { DavProp { xml: None, ..prop.clone() } }).collect())
        });
        async move { result }.boxed()
    }

    fn get_prop<'a>(&'a self, path: &'a DavPath, prop: DavProp, user: &'a String) -> FsFuture<'a, Vec<u8>> {
        self.stats.call("get_prop", user);
        let key = key(path);
        let result = self.with(|tree| {
            let node = tree.get(&key).ok_or(FsError::NotFound)?;
            node.props
                .iter()
                .find(|have| have.name == prop.name && have.namespace == prop.namespace)
                .and_then(|have| have.xml.clone())
                .ok_or(FsError::NotFound)
        });
        async move { result }.boxed()
    }
}
