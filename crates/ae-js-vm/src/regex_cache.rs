//! Compiled-pattern cache for `RegExp` execution.
//!
//! Spec: ECMA-262 §22.2.3.2 (`RegExpCreate`) compiles the `[[OriginalSource]]`
//! and `[[OriginalFlags]]` text of a pattern, and §22.2.7.2
//! (`RegExpBuiltinExec`) runs that compiled pattern. A receiver's source and
//! flags only change through `RegExp.prototype.compile` / `RegExpCreate`, so
//! repeated `exec`/`test` calls on one object must observe exactly the same
//! automaton; rebuilding it per call is pure overhead. This cache supplies the
//! reuse, keyed by the source/flags text the receiver carries.
//!
//! Construction paths (`new RegExp`, literals, `RegExp.prototype.compile`)
//! still compile eagerly so syntax errors surface at the spec-mandated moment;
//! a successful construction leaves the compiled automaton here for the
//! execution that follows.

use std::collections::HashMap;
use std::rc::Rc;

use ae_regex::{RegExp, RegexError};

/// Compiled patterns retained per realm. Large production SPAs (React/Next.js/
/// Tailwind) commonly hold several hundred distinct patterns across their
/// bundles; 2,048 prevents cache-clear thrashing while still bounding memory
/// against generated-pattern workloads.
const CAPACITY: usize = 2048;

#[derive(Debug, Default)]
pub(crate) struct RegexCache {
    by_source: HashMap<String, HashMap<String, Rc<RegExp>>>,
    len: usize,
}

impl RegexCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The compiled pattern for `source` and `flags`, compiling it on first use.
    ///
    /// # Errors
    /// Returns the syntax [`RegexError`] of the first compilation attempt for a
    /// pattern that does not compile. Errors are not retained.
    pub(crate) fn get(&mut self, source: &str, flags: &str) -> Result<Rc<RegExp>, RegexError> {
        if let Some(compiled) = self.by_source.get(source).and_then(|set| set.get(flags)) {
            return Ok(Rc::clone(compiled));
        }
        let compiled = Rc::new(RegExp::compile(source, flags)?);
        if self.len >= CAPACITY {
            self.by_source.clear();
            self.len = 0;
        }
        self.by_source
            .entry(source.to_owned())
            .or_default()
            .insert(flags.to_owned(), Rc::clone(&compiled));
        self.len += 1;
        Ok(compiled)
    }
}
