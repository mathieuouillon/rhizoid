//! A file that takes the place of another once it is whole: how
//! [`merge`](super::merge), [`compact`](super::compact) and
//! [`WriteOptions::replace_on_finish`] write.

use std::ffi::OsString;
use std::io::ErrorKind::{InvalidInput, NotFound};
use std::path::{Path, PathBuf};

use super::update::{self, LockGuard};
use super::{WritableFile, WriteOptions, file_name, open_or_make};
use crate::core::error::{Context, Error, Result, at_path};
use crate::url_hint::{PathUse, hint_url, is_url};

/// A new file, `.NAME.rhizoid-new`, written beside the file `NAME` whose
/// place it takes. Both are locked, the second if it is there, on
/// filesystems that have locks. Dropped
/// without [`commit`](Self::commit) or [`abort`](Self::abort), it stays,
/// and the next one for `NAME` writes over it.
pub(super) struct Replacement {
    /// The file replaced: a full path without links, so that neither a link
    /// nor the current directory changed meanwhile sends the rename astray.
    to: PathBuf,
    new: PathBuf,
    new_lock: LockGuard,
    to_lock: Option<LockGuard>,
}

impl Replacement {
    /// Makes the new file, empty, with the permissions of the one it
    /// replaces.
    ///
    /// # Errors
    ///
    /// `Io` if another writer has either file, and I/O errors;
    /// `InvalidInput` for what a rename would not replace as the caller
    /// means: a directory, a device, a pipe, a link to nothing.
    pub(super) fn new(path: &Path) -> Result<Self> {
        let (to, there) = target(path)?;
        let mut name = OsString::from(".");
        name.push(to.file_name().unwrap_or_default());
        name.push(".rhizoid-new");
        let new = to.with_file_name(name);
        // What is there is kept from other writers meanwhile.
        let to_lock = there.then(|| lock_replaced(&to)).transpose()?;
        let new_lock = lock_new(&new, &to)?;
        let made = Self {
            to,
            new,
            new_lock,
            to_lock,
        };
        match made.prepare() {
            Ok(()) => Ok(made),
            Err(e) => Err(made.aborted(e)),
        }
    }

    /// Empties the new file of what a run that was killed left in it, and
    /// makes it as private, or as shared, as the one it replaces.
    fn prepare(&self) -> Result<()> {
        let new = &self.new_lock.0;
        let private = || match &self.to_lock {
            Some(lock) => new.set_permissions(lock.0.metadata()?.permissions()),
            None => Ok(()),
        };
        (new.set_len(0).and_then(|()| private())).map_err(|e| at_path("create", &self.new, e))
    }

    /// A handle that writes into the new file.
    pub(super) fn sink(&self) -> Result<std::fs::File> {
        Ok(self.new_lock.0.try_clone()?)
    }

    /// What an error that leaves the file as it was says of it.
    pub(super) fn kept(&self) -> String {
        format!("`{}` is as it was", self.to.display())
    }

    /// What an error says of the new file, which is whole and could not be
    /// put in place: it may be hours of work, so it stays.
    fn left(&self) -> String {
        format!(
            "the new file is whole, and is kept as `{}`: move it, as the next one written for \
             this path takes its place",
            self.new.display()
        )
    }

    /// Renames the new file, synced, over the one it replaces.
    ///
    /// # Errors
    ///
    /// `Io` if it cannot be renamed, or if there was no file to replace and
    /// another writer now writes one there: it then stays beside it, and the
    /// error says where. `Io` too if the directory cannot be synced: the new
    /// file is then in place.
    pub(super) fn commit(mut self) -> Result<()> {
        // A file made there meanwhile is not taken from who writes it. (One
        // made between here and the rename still is: a rename cannot refuse.)
        if self.to_lock.is_none() && self.to.symlink_metadata().is_ok_and(|to| to.is_file()) {
            match lock_replaced(&self.to) {
                Ok(lock) => self.to_lock = Some(lock),
                Err(e) => {
                    return Err(e.hinting(format!(
                        "it was not there when this writer started; {}",
                        self.left()
                    )));
                }
            }
        }
        // Windows refuses to replace a file that is locked. Elsewhere both
        // stay locked: another writer that took the new file before the
        // rename would empty what is then the file replaced.
        if cfg!(windows) {
            self.to_lock = None;
        }
        if let Err(e) = std::fs::rename(&self.new, &self.to) {
            let says = format!("{}; {}", self.kept(), self.left());
            return Err(at_path("rename the new file", &self.new, e).hinting(says));
        }
        update::sync_folder(&self.to).map_err(|e| {
            at_path("sync the directory of", &self.to, e).hinting(
                "the new file is in place and whole, but a power cut may bring back what was \
                 there before",
            )
        })
    }

    /// Removes the new file: the other is as it was.
    pub(super) fn abort(self) -> Result<()> {
        std::fs::remove_file(&self.new).map_err(|e| at_path("remove the new file", &self.new, e))
    }

    /// The error `e`, after removing the new file: with the error of
    /// removing it, if that fails too.
    pub(super) fn aborted(self, e: Error) -> Error {
        match self.abort() {
            Ok(()) => e,
            Err(undo) => e.and(&undo),
        }
    }
}

/// The file `path` stands for, by its full path without links, and whether
/// it is there.
fn target(path: &Path) -> Result<(PathBuf, bool)> {
    let cannot = |e| at_path("replace", path, e);
    let refused = |what: &str| {
        Err(
            Error::invalid_input(format!("cannot replace `{}`: {what}", path.display()))
                .naming(Context::file(path)),
        )
    };
    match path.canonicalize() {
        // Nothing is there, which Linux says of a URL, and Windows that it is
        // no valid name.
        Err(e) if is_url(path) => Err(at_path("create", path, e)),
        Ok(to) => {
            // Looked at before it is opened: a rename would put a file where
            // the device or the pipe was.
            if to.metadata().map_err(cannot)?.is_file() {
                Ok((to, true))
            } else {
                refused("it is not a regular file, so no new file can take its place")
            }
        }
        Err(e) if e.kind() == NotFound => {
            if path.is_symlink() {
                return refused(
                    "it is a link to a file that is not there; make that file, or remove the link",
                );
            }
            let Some(name) = path.file_name() else {
                return refused("the path names no file");
            };
            let folder = update::folder(path).canonicalize().map_err(|e| {
                at_path("create", path, e).hinting("its directory must be there first")
            })?;
            Ok((folder.join(name), false))
        }
        Err(e) => Err(cannot(e)),
    }
}

/// Opens and locks the file `to` that is to be replaced, where files can be
/// locked.
fn lock_replaced(to: &Path) -> Result<LockGuard> {
    let open = || update::open_there(to, "replace");
    update::open_locked(to, || to.metadata(), open).map(|(lock, _)| lock)
}

/// Opens and locks, where files can be locked, the new file `new` that takes
/// the place of `to`: one that a run that was killed left there, or one made
/// now. It is not emptied yet.
fn lock_new(new: &Path, to: &Path) -> Result<LockGuard> {
    let cannot = |e| {
        at_path("create", new, e).hinting(format!("the new file would replace `{}`", to.display()))
    };
    let open = || {
        // Nothing here makes a link, or anything but a file, at this name:
        // what one names is not to be written over.
        if new.symlink_metadata().is_ok_and(|there| !there.is_file()) {
            return Err(cannot(std::io::Error::new(
                InvalidInput,
                "what is there is not a file rhizoid left, and must be removed first",
            )));
        }
        open_or_make(new).map_err(cannot)
    };
    update::open_locked(to, || new.symlink_metadata(), open).map(|(lock, _)| lock)
}

/// Writes a file that takes the place of `to` once it is whole: `write` is
/// given what makes it. On an error `to` is as it was, unless the error says
/// that the new file is in place. Returns its length.
pub(super) fn replace(
    to: &Path,
    write: impl FnOnce(&mut dyn FnMut(WriteOptions) -> Result<WritableFile>) -> Result<()>,
) -> Result<u64> {
    let new = Replacement::new(to).map_err(|e| hint_url(to, PathUse::CopyTo, e))?;
    let name = file_name(&new.to);
    let written = (|| {
        let mut sink = Some(new.sink()?);
        write(&mut |options| {
            let sink = sink
                .take()
                .ok_or_else(|| Error::malformed("a file made twice"))?;
            let mut file = WritableFile::to_sink(Box::new(sink), name.clone(), options)?;
            file.file = Some(Context::file(&new.to));
            Ok(file)
        })?;
        new.new_lock.0.sync_all()?;
        Ok(new.new_lock.0.metadata()?.len())
    })();
    match written {
        Ok(len) => new.commit().map(|()| len),
        Err(e) => Err(new.aborted(e)),
    }
}
