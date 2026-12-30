//! Table pictures made ready for the GPU ahead of time, and kept on disk.
//!
//! A modern table carries light maps of 8192 pixels a side. Decoding them all
//! takes many seconds, and holding one unpacked takes most of a gigabyte. This
//! decodes several at once within a memory budget, shrinks them as they come
//! out of the decoder, and stores the result so the next start only reads it.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;

use vpw_table::geometry::{Image, Scene};

mod blocks;
mod file;
mod layout;
mod shrink;
mod smaller;

pub use blocks::BlockFormats;
pub use layout::PictureLayout;
use layout::StoredPicture;

/// Raised whenever the stored pixels change, which retires older files.
const STORE_VERSION: u32 = 3;
const FILE_EXTENSION: &str = "picture";

/// One picture waiting on disk in the GPU's own layout.
#[derive(Clone, Debug)]
pub(crate) struct PreparedPicture {
    path: PathBuf,
    pub translucent: bool,
}

impl PreparedPicture {
    pub fn upload(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        name: &str,
    ) -> Option<wgpu::Texture> {
        match file::read(&self.path) {
            Ok(picture) => Some(crate::texture_upload::upload(
                device,
                queue,
                name,
                (picture.width, picture.height),
                picture.format.gpu(),
                picture.levels,
                &picture.bytes,
            )),
            Err(error) => {
                log::warn!("{name}: could not read {}: {error}", self.path.display());
                None
            }
        }
    }
}

/// A table's prepared pictures, by lowercase image name.
#[derive(Default)]
pub struct PreparedPictures(HashMap<String, PreparedPicture>);

impl PreparedPictures {
    pub(crate) fn get(&self, name: &str) -> Option<&PreparedPicture> {
        self.0.get(&name.to_ascii_lowercase())
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &PreparedPicture)> {
        self.0.iter()
    }
}

/// How pictures are prepared.
pub struct PictureStore {
    pub folder: PathBuf,
    /// The side of the largest square a picture may cover. A narrow one keeps
    /// up to twice that length.
    pub largest_side: u32,
    pub layout: PictureLayout,
    /// How much memory decoding may use, whatever the number of threads.
    pub memory_budget: u64,
    /// What the folder may hold before the oldest pictures leave it.
    pub disk_budget: u64,
}

impl PictureStore {
    /// Prepares every picture of the scene that only the GPU reads, and frees
    /// its source. Pictures that cannot be stored are left as they are, to be
    /// decoded during the upload.
    pub fn prepare(&self, scene: &mut Scene) -> PreparedPictures {
        if let Err(error) = std::fs::create_dir_all(&self.folder) {
            log::warn!("could not create {}: {error}", self.folder.display());
            return PreparedPictures::default();
        }
        // These two are also read by the CPU, at the size the table gave them.
        let read_by_cpu = [scene.env_image.clone(), scene.ball_decal.clone()];
        let mut jobs: Vec<&mut Image> = scene
            .images
            .iter_mut()
            .filter(|image| image.encoded.is_some() && image.rgba.is_none() && !image.redrawn)
            .filter(|image| {
                !read_by_cpu
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&image.name))
            })
            .collect();
        jobs.sort_by_key(|image| {
            std::cmp::Reverse(u64::from(image.width) * u64::from(image.height))
        });

        let budget = MemoryBudget::new(self.memory_budget);
        let next = AtomicUsize::new(0);
        let results = Mutex::new(Vec::new());
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        std::thread::scope(|scope| {
            for _ in 0..threads.min(jobs.len()) {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(image) = jobs.get(index) else { break };
                        let picture = self.prepare_one(image, index, &budget);
                        results.lock().expect("results").push((index, picture));
                    }
                });
            }
        });

        let mut prepared = HashMap::new();
        for (index, picture) in results.into_inner().expect("results") {
            let Some(picture) = picture else { continue };
            jobs[index].encoded = None;
            // As everywhere else, the first of two pictures of one name wins.
            // Files are found by name, so the order of the threads is no help.
            let name = jobs[index].name.to_ascii_lowercase();
            prepared.entry(name).or_insert(picture);
        }
        let used = prepared.values().map(|p| p.path.clone()).collect();
        if let Err(error) = self.forget_oldest(&used) {
            log::warn!("could not tidy {}: {error}", self.folder.display());
        }
        PreparedPictures(prepared)
    }

    fn prepare_one(
        &self,
        image: &Image,
        index: usize,
        budget: &MemoryBudget,
    ) -> Option<PreparedPicture> {
        let encoded = image.encoded.as_deref()?;
        let path = self.path_for(encoded);
        if let Ok(translucent) = file::is_translucent(&path) {
            // Its age says when it was last of use.
            let _ = File::open(&path).and_then(|file| file.set_modified(SystemTime::now()));
            return Some(PreparedPicture { path, translucent });
        }
        let _reserved = budget.reserve(shrink::memory_needed(image, self.largest_side));
        let side_step = match self.layout.compression {
            Some(_) => blocks::BLOCK_SIDE,
            None => 1,
        };
        let picture = shrink::decode(encoded, self.largest_side, side_step)
            .inspect_err(|error| log::warn!("{}: {error}", image.name))
            .ok()?;
        let picture = StoredPicture::new(picture, self.layout);
        // Two pictures with the same contents share a file, not a draft.
        let draft = path.with_extension(format!("part{index}"));
        let stored = file::write(&draft, &picture).and_then(|()| std::fs::rename(&draft, &path));
        if let Err(error) = stored {
            log::warn!("could not store {}: {error}", image.name);
            let _ = std::fs::remove_file(&draft);
            return None;
        }
        Some(PreparedPicture {
            path,
            translucent: picture.translucent,
        })
    }

    /// Named after everything the pixels depend on.
    fn path_for(&self, encoded: &[u8]) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        encoded.hash(&mut hasher);
        self.largest_side.hash(&mut hasher);
        self.layout.hash(&mut hasher);
        STORE_VERSION.hash(&mut hasher);
        self.folder
            .join(format!("{:016x}.{FILE_EXTENSION}", hasher.finish()))
    }

    fn forget_oldest(&self, used: &HashSet<PathBuf>) -> std::io::Result<()> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&self.folder)?.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == FILE_EXTENSION) {
                let metadata = entry.metadata()?;
                files.push((metadata.modified()?, metadata.len(), path));
            }
        }
        let mut total: u64 = files.iter().map(|(_, bytes, _)| bytes).sum();
        files.sort();
        for (_, bytes, path) in files {
            if total <= self.disk_budget {
                break;
            }
            if !used.contains(&path) {
                std::fs::remove_file(path)?;
                total -= bytes;
            }
        }
        Ok(())
    }
}

/// Holds decoders back while the others use all the memory they may.
struct MemoryBudget {
    total: u64,
    free: Mutex<u64>,
    returned: Condvar,
}

struct Reserved<'a> {
    budget: &'a MemoryBudget,
    bytes: u64,
}

impl MemoryBudget {
    fn new(total: u64) -> Self {
        Self {
            total,
            free: Mutex::new(total),
            returned: Condvar::new(),
        }
    }

    /// A picture larger than the whole budget is decoded on its own.
    fn reserve(&self, bytes: u64) -> Reserved<'_> {
        let bytes = bytes.min(self.total);
        let free = self.free.lock().expect("memory budget");
        let mut free = self
            .returned
            .wait_while(free, |free| *free < bytes)
            .expect("memory budget");
        *free -= bytes;
        Reserved {
            budget: self,
            bytes,
        }
    }
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        *self.budget.free.lock().expect("memory budget") += self.bytes;
        self.budget.returned.notify_all();
    }
}

#[cfg(test)]
mod tests;
