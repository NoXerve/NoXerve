//! A backend that keeps its spaces in memory: for tests, and for runs that
//! must give the same result every time. It reads no clock: an entry has
//! the times it was given, and none otherwise.
//!
//! Paths resolve the way `wasi:filesystem` says, and the way cap-std
//! resolves them on the node: beneath the directory a path starts from,
//! following symbolic links one name at a time, with `..` taken physically
//! (from where a link led, not from the link), and never above the starting
//! directory.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use super::{Backend, Entry, Error, Handle, Kind, NodeId, Open, Result, SetTime, Stat};

/// The most symbolic links one path may follow, as on Linux.
const MAX_LINKS: usize = 40;

/// The longest name, in bytes, as on most file systems.
const MAX_NAME: usize = 255;

/// Spaces in memory.
pub struct Memory {
    state: Mutex<State>,
}

struct State {
    nodes: BTreeMap<u64, Node>,
    next_node: u64,
    /// Every open handle and the node it refers to.
    handles: BTreeMap<u64, u64>,
    next_handle: u64,
    roots: Vec<u64>,
}

struct Node {
    body: Body,
    /// How many names it has. A root has one that it never loses.
    links: u64,
    /// How many handles have it open.
    open: u32,
    /// A directory's parent (a root's is itself).
    parent: u64,
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
}

enum Body {
    File(Vec<u8>),
    Dir(BTreeMap<String, u64>),
    Symlink(String),
}

/// Where a path leads.
struct Place {
    /// The directory that holds its last name.
    parent: u64,
    /// The last name, or none when the path names a directory itself
    /// (`.`, `..`, or a path that ends in either).
    name: Option<String>,
    /// What it names, if anything.
    node: Option<u64>,
}

impl Memory {
    /// `spaces` empty spaces.
    pub fn new(spaces: usize) -> Self {
        let mut state = State {
            nodes: BTreeMap::new(),
            next_node: 1,
            handles: BTreeMap::new(),
            next_handle: 1,
            roots: Vec::new(),
        };
        for _ in 0..spaces {
            let id = state.next_node;
            state.next_node += 1;
            state.nodes.insert(
                id,
                Node {
                    body: Body::Dir(BTreeMap::new()),
                    links: 1,
                    open: 0,
                    parent: id,
                    accessed: None,
                    modified: None,
                },
            );
            state.roots.push(id);
        }
        Self {
            state: Mutex::new(state),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl State {
    fn node(&self, id: u64) -> &Node {
        &self.nodes[&id]
    }

    fn node_mut(&mut self, id: u64) -> &mut Node {
        self.nodes.get_mut(&id).expect("a live node")
    }

    fn handle(&self, h: Handle) -> Result<u64> {
        self.handles.get(&h.0).copied().ok_or(Error::BadDescriptor)
    }

    fn entries(&self, dir: u64) -> Result<&BTreeMap<String, u64>> {
        match &self.node(dir).body {
            Body::Dir(entries) => Ok(entries),
            _ => Err(Error::NotDirectory),
        }
    }

    fn entries_mut(&mut self, dir: u64) -> Result<&mut BTreeMap<String, u64>> {
        match &mut self.node_mut(dir).body {
            Body::Dir(entries) => Ok(entries),
            _ => Err(Error::NotDirectory),
        }
    }

    fn data_mut(&mut self, file: u64) -> Result<&mut Vec<u8>> {
        match &mut self.node_mut(file).body {
            Body::File(data) => Ok(data),
            Body::Dir(_) => Err(Error::IsDirectory),
            Body::Symlink(_) => Err(Error::BadDescriptor),
        }
    }

    /// Resolves `path` beneath directory `start`. Every name but the last
    /// is followed when it is a symbolic link; the last is when `follow`
    /// says so, or when the path ends in `/`.
    fn resolve(&self, start: u64, path: &str, follow: bool) -> Result<Place> {
        if path.is_empty() {
            return Err(Error::NoEntry);
        }
        if path.starts_with('/') {
            return Err(Error::NotPermitted);
        }
        if path.contains('\0') {
            return Err(Error::Invalid);
        }
        // A trailing `/` asks for a directory, through any link.
        let trailing = path.ends_with('/');
        let follow = follow || trailing;
        // The directories from `start` to where resolution is; `..` pops
        // one, and never `start` itself.
        let mut stack = vec![start];
        let mut names: VecDeque<String> = split(path);
        let mut followed = 0;
        loop {
            let dir = *stack.last().expect("start stays");
            let entries = self.entries(dir)?;
            let Some(name) = names.pop_front() else {
                return Ok(self.itself(&stack));
            };
            let last = names.is_empty();
            match name.as_str() {
                "." => {
                    if last {
                        return Ok(self.itself(&stack));
                    }
                }
                ".." => {
                    if stack.len() == 1 {
                        return Err(Error::NotPermitted);
                    }
                    stack.pop();
                    if last {
                        return Ok(self.itself(&stack));
                    }
                }
                _ => {
                    if name.len() > MAX_NAME {
                        return Err(Error::NameTooLong);
                    }
                    let child = entries.get(&name).copied();
                    let place = |node| Place {
                        parent: dir,
                        name: Some(name.clone()),
                        node,
                    };
                    let Some(child) = child else {
                        return if last {
                            Ok(place(None))
                        } else {
                            Err(Error::NoEntry)
                        };
                    };
                    match &self.node(child).body {
                        Body::Symlink(target) if !last || follow => {
                            followed += 1;
                            if followed > MAX_LINKS {
                                return Err(Error::Loop);
                            }
                            if target.starts_with('/') {
                                return Err(Error::NotPermitted);
                            }
                            if target.is_empty() {
                                return Err(Error::NoEntry);
                            }
                            for name in split(target).into_iter().rev() {
                                names.push_front(name);
                            }
                            if trailing && last {
                                // The link's target is what must be a
                                // directory now.
                                names.push_back(".".into());
                            }
                        }
                        Body::Dir(_) => {
                            if last {
                                return Ok(place(Some(child)));
                            }
                            stack.push(child);
                        }
                        Body::File(_) if trailing && last => return Err(Error::NotDirectory),
                        Body::File(_) if !last => return Err(Error::NotDirectory),
                        Body::File(_) | Body::Symlink(_) => return Ok(place(Some(child))),
                    }
                }
            }
        }
    }

    /// The directory on top of the stack, named by itself.
    fn itself(&self, stack: &[u64]) -> Place {
        let dir = *stack.last().expect("start stays");
        Place {
            parent: dir,
            name: None,
            node: Some(dir),
        }
    }

    /// Resolves `path` to what it names.
    fn find(&self, dir: Handle, path: &str, follow: bool) -> Result<u64> {
        let start = self.handle(dir)?;
        self.resolve(start, path, follow)?
            .node
            .ok_or(Error::NoEntry)
    }

    /// Resolves `path` to a place for a new entry: its parent must be a
    /// directory that still has its name, and nothing may be there.
    fn vacant(&self, dir: Handle, path: &str) -> Result<(u64, String)> {
        let start = self.handle(dir)?;
        let place = self.resolve(start, path, false)?;
        match (place.name, place.node) {
            (Some(name), None) => {
                if self.node(place.parent).links == 0 {
                    return Err(Error::NoEntry);
                }
                Ok((place.parent, name))
            }
            _ => Err(Error::Exist),
        }
    }

    fn create(&mut self, parent: u64, name: String, body: Body) -> u64 {
        let id = self.next_node;
        self.next_node += 1;
        let is_dir = matches!(body, Body::Dir(_));
        self.nodes.insert(
            id,
            Node {
                body,
                links: 1,
                open: 0,
                parent: if is_dir { parent } else { 0 },
                accessed: None,
                modified: None,
            },
        );
        self.entries_mut(parent)
            .expect("a directory")
            .insert(name, id);
        id
    }

    /// Drops a node that has lost its last name and its last handle.
    fn collect(&mut self, id: u64) {
        let node = self.node(id);
        if node.links == 0 && node.open == 0 {
            self.nodes.remove(&id);
        }
    }

    fn stat_of(&self, id: u64) -> Stat {
        let node = self.node(id);
        let (kind, size) = match &node.body {
            Body::File(data) => (Kind::File, data.len() as u64),
            Body::Dir(_) => (Kind::Directory, 0),
            Body::Symlink(target) => (Kind::Symlink, target.len() as u64),
        };
        Stat {
            kind,
            id: NodeId(u128::from(id)),
            size,
            links: node.links,
            accessed: node.accessed,
            modified: node.modified,
            changed: None,
        }
    }

    fn set_times_of(&mut self, id: u64, accessed: SetTime, modified: SetTime) -> Result<()> {
        // Without a clock there is no "now" to give.
        if accessed == SetTime::Now || modified == SetTime::Now {
            return Err(Error::Unsupported);
        }
        let node = self.node_mut(id);
        if let SetTime::At(t) = accessed {
            node.accessed = Some(t);
        }
        if let SetTime::At(t) = modified {
            node.modified = Some(t);
        }
        Ok(())
    }

    /// Whether directory `dir` is `ancestor` or beneath it.
    fn beneath(&self, mut dir: u64, ancestor: u64) -> bool {
        loop {
            if dir == ancestor {
                return true;
            }
            let parent = self.node(dir).parent;
            if parent == dir {
                return false;
            }
            dir = parent;
        }
    }
}

/// The names of a path, without empty ones.
fn split(path: &str) -> VecDeque<String> {
    path.split('/')
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Backend for Memory {
    fn root(&self, space: usize) -> Result<Handle> {
        let mut s = self.lock();
        let root = *s.roots.get(space).ok_or(Error::BadDescriptor)?;
        let h = s.next_handle;
        s.next_handle += 1;
        s.handles.insert(h, root);
        s.node_mut(root).open += 1;
        Ok(Handle(h))
    }

    fn close(&self, handle: Handle) {
        let mut s = self.lock();
        if let Some(id) = s.handles.remove(&handle.0) {
            s.node_mut(id).open -= 1;
            s.collect(id);
        }
    }

    fn stat(&self, handle: Handle) -> Result<Stat> {
        let s = self.lock();
        let id = s.handle(handle)?;
        Ok(s.stat_of(id))
    }

    fn stat_at(&self, dir: Handle, path: &str, follow: bool) -> Result<Stat> {
        let s = self.lock();
        let id = s.find(dir, path, follow)?;
        Ok(s.stat_of(id))
    }

    fn open_at(&self, dir: Handle, path: &str, follow: bool, open: Open) -> Result<Handle> {
        let mut s = self.lock();
        let start = s.handle(dir)?;
        let place = s.resolve(start, path, follow)?;
        let id = match place.node {
            None => {
                if !open.create {
                    return Err(Error::NoEntry);
                }
                // A path that ends in `/` names a directory, which `open-at`
                // never creates.
                if path.ends_with('/') {
                    return Err(Error::IsDirectory);
                }
                if s.node(place.parent).links == 0 {
                    return Err(Error::NoEntry);
                }
                let name = place.name.expect("an absent entry has a name");
                s.create(place.parent, name, Body::File(Vec::new()))
            }
            Some(id) => {
                if open.create && open.exclusive {
                    return Err(Error::Exist);
                }
                match &s.node(id).body {
                    // Only a last name that is not followed is a link here.
                    Body::Symlink(_) => return Err(Error::Loop),
                    Body::Dir(_) if open.write || open.truncate => {
                        return Err(Error::IsDirectory);
                    }
                    Body::File(_) if open.directory => return Err(Error::NotDirectory),
                    _ => {}
                }
                if open.truncate
                    && let Body::File(data) = &mut s.node_mut(id).body
                {
                    data.clear();
                }
                id
            }
        };
        let h = s.next_handle;
        s.next_handle += 1;
        s.handles.insert(h, id);
        s.node_mut(id).open += 1;
        Ok(Handle(h))
    }

    fn read(&self, file: Handle, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut s = self.lock();
        let id = s.handle(file)?;
        let data = s.data_mut(id)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        let end = start.saturating_add(len).min(data.len());
        Ok(data[start..end].to_vec())
    }

    fn write(&self, file: Handle, offset: u64, data: &[u8]) -> Result<usize> {
        let mut s = self.lock();
        let id = s.handle(file)?;
        let bytes = s.data_mut(id)?;
        let start = usize::try_from(offset).map_err(|_| Error::FileTooLarge)?;
        let end = start.checked_add(data.len()).ok_or(Error::FileTooLarge)?;
        if bytes.len() < end {
            bytes
                .try_reserve(end - bytes.len())
                .map_err(|_| Error::InsufficientMemory)?;
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(data);
        Ok(data.len())
    }

    fn set_size(&self, file: Handle, size: u64) -> Result<()> {
        let mut s = self.lock();
        let id = s.handle(file)?;
        let bytes = s.data_mut(id)?;
        let size = usize::try_from(size).map_err(|_| Error::FileTooLarge)?;
        if size > bytes.len() {
            bytes
                .try_reserve(size - bytes.len())
                .map_err(|_| Error::InsufficientMemory)?;
        }
        bytes.resize(size, 0);
        Ok(())
    }

    fn sync(&self, handle: Handle, _data_only: bool) -> Result<()> {
        self.lock().handle(handle).map(|_| ())
    }

    fn set_times(&self, handle: Handle, accessed: SetTime, modified: SetTime) -> Result<()> {
        let mut s = self.lock();
        let id = s.handle(handle)?;
        s.set_times_of(id, accessed, modified)
    }

    fn set_times_at(
        &self,
        dir: Handle,
        path: &str,
        follow: bool,
        accessed: SetTime,
        modified: SetTime,
    ) -> Result<()> {
        let mut s = self.lock();
        let id = s.find(dir, path, follow)?;
        s.set_times_of(id, accessed, modified)
    }

    fn read_dir(&self, dir: Handle) -> Result<Vec<Entry>> {
        let s = self.lock();
        let id = s.handle(dir)?;
        Ok(s.entries(id)?
            .iter()
            .map(|(name, &child)| Entry {
                name: name.clone(),
                kind: s.stat_of(child).kind,
            })
            .collect())
    }

    fn create_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut s = self.lock();
        let (parent, name) = s.vacant(dir, path)?;
        s.create(parent, name, Body::Dir(BTreeMap::new()));
        Ok(())
    }

    fn remove_dir_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut s = self.lock();
        let start = s.handle(dir)?;
        let place = s.resolve(start, path, false)?;
        let (Some(name), Some(id)) = (place.name, place.node) else {
            return Err(if place.node.is_some() {
                Error::Invalid
            } else {
                Error::NoEntry
            });
        };
        if !s.entries(id)?.is_empty() {
            return Err(Error::NotEmpty);
        }
        s.entries_mut(place.parent)?.remove(&name);
        s.node_mut(id).links = 0;
        s.collect(id);
        Ok(())
    }

    fn unlink_at(&self, dir: Handle, path: &str) -> Result<()> {
        let mut s = self.lock();
        let start = s.handle(dir)?;
        let place = s.resolve(start, path, false)?;
        let (Some(name), Some(id)) = (place.name, place.node) else {
            return Err(if place.node.is_some() {
                Error::IsDirectory
            } else {
                Error::NoEntry
            });
        };
        if matches!(s.node(id).body, Body::Dir(_)) {
            return Err(Error::IsDirectory);
        }
        s.entries_mut(place.parent)?.remove(&name);
        s.node_mut(id).links -= 1;
        s.collect(id);
        Ok(())
    }

    fn rename_at(&self, old_dir: Handle, old: &str, new_dir: Handle, new: &str) -> Result<()> {
        let mut s = self.lock();
        let from = s.handle(old_dir)?;
        let to = s.handle(new_dir)?;
        let source = s.resolve(from, old, false)?;
        let (Some(old_name), Some(moved)) = (source.name, source.node) else {
            return Err(if source.node.is_some() {
                Error::Invalid
            } else {
                Error::NoEntry
            });
        };
        let target = s.resolve(to, new, false)?;
        let Some(new_name) = target.name else {
            return Err(Error::Invalid);
        };
        if s.node(target.parent).links == 0 {
            return Err(Error::NoEntry);
        }
        let moving_dir = matches!(s.node(moved).body, Body::Dir(_));
        if let Some(replaced) = target.node {
            if replaced == moved {
                return Ok(());
            }
            match (&s.node(replaced).body, moving_dir) {
                (Body::Dir(entries), true) if !entries.is_empty() => return Err(Error::NotEmpty),
                (Body::Dir(_), true) => {}
                (_, true) => return Err(Error::NotDirectory),
                (Body::Dir(_), false) => return Err(Error::IsDirectory),
                (_, false) => {}
            }
        }
        if moving_dir && s.beneath(target.parent, moved) {
            return Err(Error::Invalid);
        }
        s.entries_mut(source.parent)?.remove(&old_name);
        if let Some(replaced) = target.node {
            s.entries_mut(target.parent)?.remove(&new_name);
            s.node_mut(replaced).links -= 1;
            s.collect(replaced);
        }
        s.entries_mut(target.parent)?.insert(new_name, moved);
        if moving_dir {
            s.node_mut(moved).parent = target.parent;
        }
        Ok(())
    }

    fn symlink_at(&self, dir: Handle, target: &str, path: &str) -> Result<()> {
        let mut s = self.lock();
        let (parent, name) = s.vacant(dir, path)?;
        s.create(parent, name, Body::Symlink(target.to_owned()));
        Ok(())
    }

    fn readlink_at(&self, dir: Handle, path: &str) -> Result<String> {
        let s = self.lock();
        let id = s.find(dir, path, false)?;
        match &s.node(id).body {
            Body::Symlink(target) if target.starts_with('/') => Err(Error::NotPermitted),
            Body::Symlink(target) => Ok(target.clone()),
            _ => Err(Error::Invalid),
        }
    }
}
