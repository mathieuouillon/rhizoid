//! The error type shared by every layer, in the style of `std::io::Error`.

use core::fmt;
use std::error::Error as StdError;
use std::path::Path;

use rhizoid_source::FileOffset;

/// What went wrong, for matching. Fieldless and `Copy`, like `io::ErrorKind`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// An I/O error of the underlying source or sink.
    Io,
    /// A length or offset points past the end of the available bytes.
    UnexpectedEof,
    /// The bytes do not start with the `root` magic.
    NotRootFile,
    /// A structure on disk is inconsistent.
    Malformed,
    /// A version of a structure this library does not understand.
    UnsupportedVersion,
    /// A compression block with an unknown algorithm tag.
    UnknownCompression,
    /// A compressed block failed to decompress.
    Decompress,
    /// A codec failed to compress a block: its error, or its panic, caught.
    Compress,
    /// A read would take more than the [`ReadLimits`](crate::ReadLimits)
    /// allow, or what is written is larger than the format can hold.
    LimitExceeded,
    /// No object at the requested path, or no file or credential where
    /// one was named.
    NotFound,
    /// A malformed object path.
    InvalidPath,
    /// The operation is not supported (yet, or by this source/sink).
    Unsupported,
    /// Strict mode turned a tolerated irregularity into an error.
    Strict,
    /// The object is not of the class requested.
    ClassMismatch,
    /// Values are not of the type they are read or written as.
    TypeMismatch,
    /// An argument, or a value given to a writer, is not valid.
    InvalidInput,
    /// Something of that name is there already, or is being written.
    AlreadyExists,
    /// Access refused: by a server, or to a credential that is not used
    /// (a proxy others can read, a certificate that is not trusted).
    PermissionDenied,
    /// An error raised by user code through [`Error::custom`].
    Other,
}

impl ErrorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Io => "i/o error",
            Self::UnexpectedEof => "unexpected end of data",
            Self::NotRootFile => "not a ROOT file",
            Self::Malformed => "malformed data",
            Self::UnsupportedVersion => "unsupported version",
            Self::UnknownCompression => "unknown compression algorithm",
            Self::Decompress => "decompression failed",
            Self::Compress => "compression failed",
            Self::LimitExceeded => "limit exceeded",
            Self::NotFound => "not found",
            Self::InvalidPath => "invalid object path",
            Self::Unsupported => "unsupported",
            Self::Strict => "rejected by strict mode",
            Self::ClassMismatch => "class mismatch",
            Self::TypeMismatch => "type mismatch",
            Self::InvalidInput => "invalid input",
            Self::AlreadyExists => "already exists",
            Self::PermissionDenied => "permission denied",
            Self::Other => "error",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where in the file an error happened. Gathered as the error bubbles up.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Context {
    /// A byte offset in the file.
    Offset(FileOffset),
    /// The key (object path) being read.
    Key(String),
    /// The class being decoded.
    Class(String),
    /// The file being read or written, in an error of opening it, of writing
    /// it, or of one of several.
    File(String),
    /// The column being read or written.
    Column(String),
    /// The member being read: its name, then its class.
    Member(String, String),
}

impl Context {
    pub(crate) fn file(path: &Path) -> Self {
        Self::File(path.display().to_string())
    }

    pub(crate) fn member(name: impl Into<String>, class: impl Into<String>) -> Self {
        Self::Member(name.into(), class.into())
    }
}

impl fmt::Display for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offset(o) => write!(f, "at offset {o}"),
            Self::Class(c) => write!(f, "in class {c}"),
            Self::Key(k) => write!(f, "in key `{k}`"),
            Self::Column(c) => write!(f, "in column `{c}`"),
            Self::Member(m, c) => write!(f, "in member {m} of {c}"),
            Self::File(p) => write!(f, "in file `{p}`"),
        }
    }
}

/// The constructors of [`Error`] for the kinds that are made in many places.
macro_rules! constructors {
    ($($name:ident: $kind:ident),+ $(,)?) => {
        impl Error {
            $(
                #[cold]
                pub(crate) fn $name(message: impl Into<String>) -> Self {
                    Self::new(ErrorKind::$kind, message)
                }
            )+
        }
    };
}

constructors! {
    unexpected_eof: UnexpectedEof,
    malformed: Malformed,
    decompress: Decompress,
    limit_exceeded: LimitExceeded,
    not_found: NotFound,
    invalid_path: InvalidPath,
    unsupported: Unsupported,
    class_mismatch: ClassMismatch,
    type_mismatch: TypeMismatch,
    invalid_input: InvalidInput,
    already_exists: AlreadyExists,
}

/// The error type of `rhizoid-io`: one pointer wide, opaque, with a
/// [`kind`](Error::kind) to match on and context to read.
pub struct Error(Box<Inner>);

struct Inner {
    kind: ErrorKind,
    message: String,
    context: Vec<Context>,
    /// The file or the key, if the message names it.
    named: Option<Context>,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

impl Error {
    /// An error of `kind` with a message, like `std::io::Error::new`; for
    /// adapter crates that report rhizoid errors.
    #[cold]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self(Box::new(Inner {
            kind,
            message: message.into(),
            context: Vec::new(),
            named: None,
            source: None,
        }))
    }

    /// Creates an error from user code, for example a hand-written decoder.
    #[cold]
    pub fn custom(message: impl fmt::Display) -> Self {
        Self::new(ErrorKind::Other, message.to_string())
    }

    /// This error again, without its source: for an error kept until it
    /// can be returned, in a value that is cloned.
    pub(crate) fn replicate(&self) -> Self {
        Self(Box::new(Inner {
            kind: self.0.kind,
            message: self.0.message.clone(),
            context: self.0.context.clone(),
            named: self.0.named.clone(),
            source: None,
        }))
    }

    /// Returns what went wrong.
    pub fn kind(&self) -> ErrorKind {
        self.0.kind
    }

    /// Whether the source of the bytes failed (a lost connection, a refused
    /// request, a disk error), whatever the kind of its error, and not what
    /// the bytes say. Nothing is known then of the bytes that were not read:
    /// they are not to be taken for damage, nor made up for.
    pub(crate) fn source_failed(&self) -> bool {
        // Codecs that read a stream give an `io::Error` too, for a block
        // that is corrupt.
        self.0.kind != ErrorKind::Decompress
            && self
                .0
                .source
                .as_ref()
                .is_some_and(|e| e.is::<std::io::Error>())
    }

    /// The error, saying that `what` was being read if the source failed:
    /// its own message names nothing in the file. Damage is described where
    /// it is found, and stays as it is.
    #[must_use]
    pub(crate) fn reading(mut self, what: &str) -> Self {
        if self.source_failed() {
            self.0.message = format!("cannot read {what}: {}", self.0.message);
        }
        self
    }

    /// Returns the innermost file offset recorded in the context, if any.
    pub fn offset(&self) -> Option<FileOffset> {
        self.context().find_map(|c| match c {
            Context::Offset(o) => Some(*o),
            _ => None,
        })
    }

    /// Returns the object path recorded in the context, if any.
    pub fn object_path(&self) -> Option<&str> {
        self.context().find_map(|c| match c {
            Context::Key(k) => Some(k.as_str()),
            _ => None,
        })
    }

    /// Returns the context, innermost first.
    pub fn context(&self) -> impl Iterator<Item = &Context> {
        self.0.context.iter().chain(&self.0.named)
    }

    #[must_use]
    pub(crate) fn with_context(mut self, context: Context) -> Self {
        // Nothing is named twice: a path says the directories it is in.
        let says = |c: &Context| match (c, &context) {
            // One file: what another one was read into, or written from.
            // One column: the innermost, which is the one that failed, and
            // names the branches it is in.
            (Context::File(_), Context::File(_)) | (Context::Column(_), Context::Column(_)) => true,
            (Context::Key(path), Context::Key(dir)) => path
                .strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
            (c, context) => c == context,
        };
        if !self.context().any(says) {
            self.0.context.push(context);
        }
        self
    }

    /// The error with a hint after its message.
    #[must_use]
    pub(crate) fn hinting(mut self, hint: impl fmt::Display) -> Self {
        self.0.message = format!("{}; {hint}", self.0.message);
        self
    }

    /// The error, and a second one that happened while handling it: the
    /// message says both, and the kind, the context and the source stay
    /// the first one's. The second's context is said only where the first
    /// does not say it already.
    #[must_use]
    pub(crate) fn and(mut self, other: &Error) -> Self {
        let own: Vec<String> = other
            .0
            .context
            .iter()
            .filter(|c| !self.0.context.contains(c))
            .map(ToString::to_string)
            .collect();
        self.0.message = if own.is_empty() {
            format!("{}; and {}", self.0.message, other.0.message)
        } else {
            format!(
                "{}; and {} ({})",
                self.0.message,
                other.0.message,
                own.join(", ")
            )
        };
        self
    }

    /// The error with what the message names.
    #[must_use]
    pub(crate) fn naming(mut self, context: Context) -> Self {
        self.0.named = Some(context);
        self
    }

    #[must_use]
    pub(crate) fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.0.source = Some(Box::new(source));
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)?;
        for (i, c) in self.0.context.iter().enumerate() {
            f.write_str(if i == 0 { " (" } else { ", " })?;
            write!(f, "{c}")?;
        }
        if !self.0.context.is_empty() {
            f.write_str(")")?;
        }
        Ok(())
    }
}

/// Written for `unwrap()` output: kind, message and context on separate lines.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} ({})", self.0.message, self.0.kind)?;
        for c in &self.0.context {
            writeln!(f, "    {c}")?;
        }
        if let Some(s) = &self.0.source {
            writeln!(f, "    caused by: {s}")?;
        }
        Ok(())
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0
            .source
            .as_deref()
            .map(|s| s as &(dyn StdError + 'static))
    }
}

impl From<std::io::Error> for Error {
    #[cold]
    fn from(e: std::io::Error) -> Self {
        // The kinds a caller acts on keep their meaning.
        let kind = match e.kind() {
            std::io::ErrorKind::UnexpectedEof => ErrorKind::UnexpectedEof,
            std::io::ErrorKind::NotFound => ErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied => ErrorKind::PermissionDenied,
            std::io::ErrorKind::Unsupported => ErrorKind::Unsupported,
            std::io::ErrorKind::InvalidInput => ErrorKind::InvalidInput,
            _ => ErrorKind::Io,
        };
        Self::new(kind, e.to_string()).with_source(e)
    }
}

/// The error of opening, creating or listing the file at `path`, naming it.
#[cold]
pub(crate) fn at_path(what: &str, path: &Path, e: std::io::Error) -> Error {
    let e = Error::from(e);
    let message = format!("cannot {what} `{}`: {e}", path.display());
    Error(Box::new(Inner { message, ..*e.0 })).naming(Context::file(path))
}

/// `Result` with [`Error`] as the default error type.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Adds context to errors.
pub(crate) trait ResultExt<T> {
    fn context(self, context: Context) -> Result<T>;
}

impl<T> ResultExt<T> for Result<T> {
    fn context(self, context: Context) -> Result<T> {
        self.map_err(|e| e.with_context(context))
    }
}

/// A tolerated irregularity, reported instead of failing (lenient mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    kind: DiagnosticKind,
    message: String,
    offset: Option<FileOffset>,
}

/// The kind of a [`Diagnostic`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticKind {
    /// The file was not closed or is truncated; its key list was rebuilt by
    /// walking the records, as ROOT's recovery does.
    Recovered,
    /// A structure was irregular but readable.
    Irregular,
    /// An update kept bytes it no longer needs, as something that may use
    /// them could not be read
    /// ([`FileWriter::finish_reported`](crate::FileWriter::finish_reported)).
    SpaceKept,
}

impl Diagnostic {
    pub(crate) fn new(
        kind: DiagnosticKind,
        message: impl Into<String>,
        offset: Option<FileOffset>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            offset,
        }
    }

    /// Returns the kind of irregularity.
    pub fn kind(&self) -> DiagnosticKind {
        self.kind
    }

    /// Returns the human-readable description.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the file offset concerned, if known.
    pub fn offset(&self) -> Option<FileOffset> {
        self.offset
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(o) = self.offset {
            write!(f, " (at offset {o})")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key is named once: a path says the directories it is in, and
    /// only those.
    #[test]
    fn keys_are_named_once() {
        let named = |inner: &str, outer: &str| {
            Error::malformed("x")
                .with_context(Context::Key(inner.to_owned()))
                .with_context(Context::Key(outer.to_owned()))
                .context()
                .count()
        };
        assert_eq!(named("d/k", "d"), 1);
        assert_eq!(named("d", "d"), 1);
        assert_eq!(named("dd/k", "d"), 2);
        assert_eq!(named("d", "e"), 2);
    }

    #[test]
    fn error_is_one_pointer_wide() {
        assert_eq!(size_of::<Error>(), size_of::<usize>());
    }

    #[test]
    fn display_includes_context_innermost_first() {
        let e = Error::unexpected_eof("unexpected end of buffer (needed 8, had 3)")
            .with_context(Context::Offset(FileOffset::new(0x1f3a0)))
            .with_context(Context::Class("TH1D".into()))
            .with_context(Context::Key("dir/hist;2".into()));
        assert_eq!(
            e.to_string(),
            "unexpected end of buffer (needed 8, had 3) (at offset 0x1f3a0, in class TH1D, in key `dir/hist;2`)"
        );
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(e.offset(), Some(FileOffset::new(0x1f3a0)));
        assert_eq!(e.object_path(), Some("dir/hist;2"));
    }

    #[test]
    fn members_and_columns_are_named() {
        let e = Error::type_mismatch("expected a number, found a string")
            .with_context(Context::member("fN", "Hit"))
            .with_context(Context::Column("hits".into()));
        assert_eq!(
            e.to_string(),
            "expected a number, found a string (in member fN of Hit, in column `hits`)"
        );
        assert_eq!(e.kind(), ErrorKind::TypeMismatch);
    }

    /// A column is named once: the innermost, which names the branches it is
    /// in, is kept, and the ones around it add nothing.
    #[test]
    fn a_column_is_named_once() {
        let e = Error::malformed("bad basket")
            .with_context(Context::Column("jets/pt".into()))
            .with_context(Context::Column("jets".into()))
            .with_context(Context::Key("events".into()));
        assert_eq!(
            e.to_string(),
            "bad basket (in column `jets/pt`, in key `events`)"
        );
    }

    /// A second error is said after the first, which keeps its kind, its
    /// context and its source.
    #[test]
    fn a_second_error_joins_the_first() {
        let first = Error::from(std::io::Error::other("disk full"))
            .with_context(Context::Key("d/t".into()))
            .naming(Context::Key("d/t".into()));
        let second = Error::invalid_input("cannot undo").with_context(Context::Key("u".into()));
        let e = first.and(&second);
        assert_eq!(e.kind(), ErrorKind::Io);
        assert_eq!(
            e.to_string(),
            "disk full; and cannot undo (in key `u`) (in key `d/t`)"
        );
        assert_eq!(e.object_path(), Some("d/t"));
        assert_eq!(e.context().count(), 2);
        assert!(e.source().is_some());
        // What both are in is said once, by the first.
        let file = || Context::File("f.root".into());
        let first = Error::invalid_input("cannot undo").with_context(file());
        let second = Error::from(std::io::Error::other("cannot close")).with_context(file());
        assert_eq!(
            first.and(&second).to_string(),
            "cannot undo; and cannot close (in file `f.root`)"
        );
    }

    #[test]
    fn io_eof_maps_to_unexpected_eof() {
        let e: Error = std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into();
        assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
        assert!(e.source().is_some());
    }

    /// An error of the source is told from damage, of the same kind or not:
    /// by where it comes from.
    #[test]
    fn errors_of_the_source_are_not_damage() {
        use std::io::ErrorKind as Io;
        for kind in [Io::UnexpectedEof, Io::TimedOut, Io::PermissionDenied] {
            let e = Error::from(std::io::Error::from(kind)).with_context(Context::Key("k".into()));
            assert!(e.source_failed(), "{kind:?}");
            let message = format!("cannot read the key list: {e}");
            assert_eq!(e.reading("the key list").to_string(), message);
        }
        for e in [
            Error::unexpected_eof("past the end"),
            Error::malformed("bad"),
            Error::decompress("corrupt"),
            Error::decompress("corrupt").with_source(std::io::Error::other("bad block")),
            Error::malformed("bad").with_source(Error::malformed("worse")),
        ] {
            assert!(!e.source_failed(), "{e:?}");
            let message = e.to_string();
            assert_eq!(e.reading("the key list").to_string(), message);
        }
    }

    #[test]
    fn kinds_and_diagnostics_display() {
        assert_eq!(ErrorKind::NotFound.to_string(), "not found");
        assert_eq!(ErrorKind::Malformed.to_string(), "malformed data");
        let d = Diagnostic::new(
            DiagnosticKind::Recovered,
            "kept going",
            Some(FileOffset::new(0x40)),
        );
        assert_eq!(d.message(), "kept going");
        assert_eq!(d.offset(), Some(FileOffset::new(0x40)));
        assert_eq!(d.to_string(), "kept going (at offset 0x40)");
        let d = Diagnostic::new(DiagnosticKind::Recovered, "no offset", None);
        assert_eq!(d.to_string(), "no offset");
    }

    /// What a system cannot do, and what it is given wrong, keep their
    /// kinds.
    #[test]
    fn io_kinds_callers_act_on_are_kept() {
        for (io, kind) in [
            (std::io::ErrorKind::Unsupported, ErrorKind::Unsupported),
            (std::io::ErrorKind::InvalidInput, ErrorKind::InvalidInput),
            (std::io::ErrorKind::Other, ErrorKind::Io),
        ] {
            let e = Error::from(std::io::Error::from(io));
            assert_eq!(e.kind(), kind, "{io:?}");
        }
    }
}
