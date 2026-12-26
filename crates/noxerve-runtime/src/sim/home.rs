//! What a [`Home`] gives the driver of a worker that runs there. That is
//! the world's clock and randomness, the files of its machine, and the
//! world's executor for its tasks.

use super::*;

impl Platform for Home {
    fn now(&self) -> Instant {
        self.world.0.epoch + self.world.now()
    }

    fn sleep_until(&self, at: Instant) -> BoxFuture<'static, ()> {
        // A process wakes a little late.
        let late = Duration::from_micros(self.world.draw(2_000));
        let at = at.saturating_duration_since(self.world.0.epoch) + late;
        Box::pin(self.world.until(at))
    }

    fn storage(&self) -> Arc<dyn Storage> {
        Arc::new(self.clone())
    }

    fn starts(&self) -> Arc<Starts> {
        self.starts.clone()
    }

    fn random(&self, bytes: &mut [u8]) -> std::io::Result<()> {
        let mut s = self.world.lock();
        for chunk in bytes.chunks_mut(8) {
            let word = s.rng.next().to_be_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        Ok(())
    }
}

/// The files of the home's machine, which outlive its processes.
impl Storage for Home {
    fn read(&self, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
        let s = self.world.lock();
        let files = s.files.get(&self.machine);
        Ok(files.and_then(|f| f.get(path)).cloned())
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("wrote {}", path.display()));
        s.meter.wrote(self.id, self.machine, path, bytes.len());
        let files = s.files.entry(self.machine).or_default();
        files.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("appended to {}", path.display()));
        s.meter.appended(self.id, self.machine, path, bytes.len());
        let files = s.files.entry(self.machine).or_default();
        files
            .entry(path.to_path_buf())
            .or_default()
            .extend_from_slice(bytes);
        Ok(())
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("removed {}", path.display()));
        s.files.entry(self.machine).or_default().remove(path);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        let mut s = self.world.lock();
        s.heard(self.id, &format!("renamed {}", from.display()));
        s.meter.renamed(self.id, self.machine, from, to);
        let files = s.files.entry(self.machine).or_default();
        // A directory is the files below it.
        let below = |f: &PathBuf| f.starts_with(from);
        let moved: Vec<PathBuf> = files.keys().filter(|f| below(f)).cloned().collect();
        if moved.is_empty() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        for file in moved {
            let Some(bytes) = files.remove(&file) else {
                continue;
            };
            let below = file.strip_prefix(from).expect("a file below");
            let to = match below.as_os_str().is_empty() {
                true => to.to_path_buf(),
                false => to.join(below),
            };
            files.insert(to, bytes);
        }
        Ok(())
    }

    fn list(&self, path: &Path) -> std::io::Result<Vec<String>> {
        let s = self.world.lock();
        let names: BTreeSet<String> = (s.files.get(&self.machine).into_iter().flatten())
            .filter_map(|(file, _)| {
                let below = file.strip_prefix(path).ok()?;
                let name = below.components().next()?;
                Some(name.as_os_str().to_str()?.to_string())
            })
            .collect();
        Ok(names.into_iter().collect())
    }

    fn lock(&self, path: &Path) -> std::io::Result<Option<Lock>> {
        let file = (self.machine, path.to_path_buf());
        let new = self.world.lock().locks.insert(file.clone());
        Ok(new.then(|| -> Lock {
            Box::new(Locked {
                world: self.world.clone(),
                file,
            })
        }))
    }
}

/// A locked file. The lock ends with the task that keeps it, and so when
/// its process crashes.
struct Locked {
    world: World,
    file: (u64, PathBuf),
}

impl Drop for Locked {
    fn drop(&mut self) {
        self.world.lock().locks.remove(&self.file);
    }
}

impl Executor for Home {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> Task {
        self.world.add(self.id, task)
    }

    fn block(&self, work: Box<dyn FnOnce() + Send>) {
        let most = self.world.lock().disk.as_micros() as u64;
        let takes = Duration::from_micros(self.world.draw(most));
        let wait = self.world.sleep(takes);
        self.world.add(
            self.id,
            Box::pin(async move {
                wait.await;
                work();
            }),
        );
    }
}
