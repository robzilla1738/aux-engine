#![forbid(unsafe_code)]

//! Host-side font broker for sandboxed macOS renderer and decoder roles.
//!
//! Because `renderer.sb`, `decoder.sb`, and `extension-host.sb` deny all
//! filesystem and Mach service lookups, font bytes are resolved on the host
//! strictly within configured canonical root directories and bounded in size.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Upper bound on a single brokered font file (32 MiB).
pub const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;

/// Allowed lowercase font file extensions.
const ALLOWED_EXTENSIONS: &[&str] = &["ttf", "otf", "ttc", "otc", "woff", "woff2"];

/// Maximum directory recursion depth when enumerating brokered fonts.
const MAX_LIST_DEPTH: usize = 3;

/// Errors returned when a font broker request is rejected or fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontBrokerError {
    /// The requested path escaped allowed roots, used invalid components, or
    /// named a disallowed file type.
    Denied(String),
    /// The font file exceeded [`MAX_FONT_BYTES`].
    TooLarge {
        /// Actual byte size of the file.
        bytes: u64,
    },
    /// The font file could not be found or read.
    Io(String),
}

impl fmt::Display for FontBrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(reason) => write!(f, "font broker denied: {reason}"),
            Self::TooLarge { bytes } => {
                write!(
                    f,
                    "font broker file too large: {bytes} > {MAX_FONT_BYTES} bytes"
                )
            }
            Self::Io(message) => write!(f, "font broker I/O error: {message}"),
        }
    }
}

impl std::error::Error for FontBrokerError {}

/// Host-side font file broker restricted to canonical root directories.
#[derive(Debug, Clone)]
pub struct FontBroker {
    roots: Vec<PathBuf>,
}

impl FontBroker {
    /// Creates a broker restricted to the canonicalized subset of `roots` that exist.
    #[must_use]
    pub fn with_roots<I, P>(roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut canonical = Vec::new();
        for root in roots {
            if let Ok(resolved) = fs::canonicalize(root.as_ref())
                && resolved.is_dir()
                && !canonical.contains(&resolved)
            {
                canonical.push(resolved);
            }
        }
        Self { roots: canonical }
    }

    /// Creates a broker rooted at standard read-only macOS system font directories.
    #[must_use]
    pub fn system_default() -> Self {
        Self::with_roots(["/System/Library/Fonts", "/Library/Fonts"])
    }

    /// Returns the canonical root directories this broker permits.
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Reads one font file strictly inside [`Self::roots`], enforcing extension
    /// and [`MAX_FONT_BYTES`] bounds.
    ///
    /// # Errors
    /// Returns [`FontBrokerError::Denied`] on traversal, symlink escape, or
    /// non-font extensions; [`FontBrokerError::TooLarge`] above
    /// [`MAX_FONT_BYTES`]; or [`FontBrokerError::Io`] on filesystem failure.
    pub fn open_font(&self, requested: &Path) -> Result<Vec<u8>, FontBrokerError> {
        let raw = requested
            .to_str()
            .ok_or_else(|| FontBrokerError::Denied("non-UTF-8 path".to_owned()))?;
        if raw.contains('\0') {
            return Err(FontBrokerError::Denied("interior NUL".to_owned()));
        }
        if !requested.is_absolute() {
            return Err(FontBrokerError::Denied("path must be absolute".to_owned()));
        }
        if requested
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(FontBrokerError::Denied("parent traversal".to_owned()));
        }
        if !has_font_extension(requested) {
            return Err(FontBrokerError::Denied(
                "disallowed file extension".to_owned(),
            ));
        }

        let canonical =
            fs::canonicalize(requested).map_err(|err| FontBrokerError::Io(err.to_string()))?;
        if !self.is_under_root(&canonical) {
            return Err(FontBrokerError::Denied(
                "resolved path outside allowed font roots".to_owned(),
            ));
        }
        if !has_font_extension(&canonical) {
            return Err(FontBrokerError::Denied(
                "resolved target has disallowed extension".to_owned(),
            ));
        }

        let metadata =
            fs::metadata(&canonical).map_err(|err| FontBrokerError::Io(err.to_string()))?;
        if !metadata.is_file() {
            return Err(FontBrokerError::Denied("target is not a file".to_owned()));
        }
        if metadata.len() > MAX_FONT_BYTES {
            return Err(FontBrokerError::TooLarge {
                bytes: metadata.len(),
            });
        }

        let file =
            fs::File::open(&canonical).map_err(|err| FontBrokerError::Io(err.to_string()))?;
        let mut bytes = Vec::new();
        let cap = MAX_FONT_BYTES.saturating_add(1);
        file.take(cap)
            .read_to_end(&mut bytes)
            .map_err(|err| FontBrokerError::Io(err.to_string()))?;
        let actual = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if actual > MAX_FONT_BYTES {
            return Err(FontBrokerError::TooLarge { bytes: actual });
        }
        Ok(bytes)
    }

    /// Enumerates allowed font files beneath [`Self::roots`] up to bounded depth.
    #[must_use]
    pub fn list_fonts(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for root in &self.roots {
            collect_fonts(self, root, 0, &mut out);
        }
        out.sort();
        out.dedup();
        out
    }

    fn is_under_root(&self, canonical: &Path) -> bool {
        self.roots.iter().any(|root| canonical.starts_with(root))
    }
}

fn has_font_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ALLOWED_EXTENSIONS
                .iter()
                .any(|ok| ext.eq_ignore_ascii_case(ok))
        })
}

fn collect_fonts(broker: &FontBroker, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_LIST_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(canonical) = fs::canonicalize(&path) else {
            continue;
        };
        if !broker.is_under_root(&canonical) {
            continue;
        }
        if canonical.is_dir() {
            collect_fonts(broker, &canonical, depth + 1, out);
        } else if canonical.is_file() && has_font_extension(&canonical) {
            out.push(canonical);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{FontBroker, FontBrokerError};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ae-font-broker-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn allows_font_inside_root_and_denies_traversal_symlinks_and_other_extensions() {
        let root = temp_root("main");
        let outside = temp_root("outside");
        let font = root.join("sample.ttf");
        let note = root.join("notes.txt");
        let secret_font = outside.join("secret.otf");
        let escape_link = root.join("escape.otf");

        assert!(fs::write(&font, b"OTTOtest").is_ok());
        assert!(fs::write(&note, b"not-a-font").is_ok());
        assert!(fs::write(&secret_font, b"outside").is_ok());
        assert!(symlink(&secret_font, &escape_link).is_ok());

        let broker = FontBroker::with_roots([&root]);
        assert_eq!(
            broker.open_font(&font).ok().as_deref(),
            Some(b"OTTOtest".as_slice())
        );
        assert!(matches!(
            broker.open_font(&note),
            Err(FontBrokerError::Denied(_))
        ));
        assert!(matches!(
            broker.open_font(&escape_link),
            Err(FontBrokerError::Denied(_))
        ));
        assert!(matches!(
            broker.open_font(&root.join("../outside/secret.otf")),
            Err(FontBrokerError::Denied(_))
        ));
        assert!(matches!(
            broker.open_font(std::path::Path::new("sample.ttf")),
            Err(FontBrokerError::Denied(_))
        ));

        let listed = broker.list_fonts();
        assert_eq!(listed.len(), 1);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
