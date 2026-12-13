//! Classic inline scripts for one already-parsed document.
//!
//! Spec: WHATWG HTML §4.12.1 (prepare a script) and the JavaScript MIME type
//! list. The walk runs after the parse, which is when a parser-inserted
//! classic script without `async` or `defer`, and every `defer` script, would
//! execute. A classic `src` loads only when the caller supplies a fetch.
//! Module scripts and non-JavaScript
//! types are skipped. A script inside an HTML `<template>` does not run.
//! `document.write` from these scripts is not implemented, and a script
//! inserted by an earlier script is not picked up by this single walk.

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};

use crate::{RuntimeError, WindowProxy};

/// Bytecode instructions available to one classic script and to each later
/// animation-frame pump on the same realm.
///
/// A runaway script becomes a host error instead of hanging the renderer. The
/// budget is reset at the start of every evaluation from the realm's fuel.
const CLASSIC_SCRIPT_INSTRUCTION_FUEL: u64 = 10_000_000;

/// HTML namespace, WHATWG Infra §6.
const HTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

/// JavaScript MIME type essences, WHATWG HTML "JavaScript MIME type".
const JAVASCRIPT_MIME_TYPES: [&str; 16] = [
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

/// Classic scripts evaluated for one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicScriptReport {
    /// Scripts whose source was evaluated, including those that threw.
    pub executed: usize,
    /// Display text of each evaluation that failed, in document order.
    pub errors: Vec<String>,
}

/// What a caller did with one classic `src`.
#[derive(Debug)]
pub enum ClassicScriptLoad {
    /// No fetch was attempted. The script stays inert.
    Inert,
    /// The fetch was attempted and the file was not readable.
    Missing,
    /// The fetched source.
    Source(String),
}

struct ClassicItem {
    slot: NodeSlot,
    kind: ClassicKind,
}

enum ClassicKind {
    Inline(String),
    External(String),
}

impl WindowProxy {
    /// Evaluates the document's classic inline scripts in tree order.
    ///
    /// A syntax error, exception, or host failure is recorded in
    /// [`ClassicScriptReport::errors`] and the walk continues. The realm's
    /// instruction fuel is set to [`CLASSIC_SCRIPT_INSTRUCTION_FUEL`] and left
    /// there, so a following animation-frame pump has the same bound.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a node
    /// cannot be read. Evaluation failures are not errors of this function.
    pub fn run_classic_scripts(&mut self) -> Result<ClassicScriptReport, RuntimeError> {
        self.run_classic_scripts_with(|_| ClassicScriptLoad::Inert)
    }

    /// Like [`Self::run_classic_scripts`], but `load` may supply a classic `src`.
    ///
    /// [`ClassicScriptLoad::Inert`] leaves that script unexecuted and uncounted.
    /// [`ClassicScriptLoad::Missing`] records an error and does not run the
    /// element's inline text. A fetched source is evaluated like an inline script.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed or a node
    /// cannot be read. Evaluation failures and a missing fetch are recorded in
    /// the report, not returned.
    pub fn run_classic_scripts_with(
        &mut self,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let items = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            collect_classic_scripts(&document)?
        };
        self.set_instruction_fuel(CLASSIC_SCRIPT_INSTRUCTION_FUEL);
        let mut report = ClassicScriptReport {
            executed: 0,
            errors: Vec::new(),
        };
        for item in items {
            let item_report = self.run_classic_item(item, &mut load);
            report.executed += item_report.executed;
            report.errors.extend(item_report.errors);
        }
        Ok(report)
    }

    /// Evaluates one classic script element unless it was already prepared.
    ///
    /// This entry point lets a streaming parser run a parser-inserted script at
    /// its end tag instead of waiting until the document is complete. The
    /// element is marked prepared even when its external source is missing: a
    /// failed parser-inserted script does not become executable again later.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when no document is installed, `script` is
    /// unreadable, or the node is not a script in the document being prepared.
    /// Evaluation failures are recorded in the report, not returned.
    pub fn run_classic_script_element_with(
        &mut self,
        script: NodeSlot,
        mut load: impl FnMut(&str) -> ClassicScriptLoad,
    ) -> Result<ClassicScriptReport, RuntimeError> {
        let item = {
            let document = self
                .document()
                .ok_or(RuntimeError::Dom(DomError::InvalidState))?;
            if !is_html(&document, script, "script")? {
                return Err(RuntimeError::Dom(DomError::InvalidState));
            }
            classic_source(&document, script)?
        };
        self.set_instruction_fuel(CLASSIC_SCRIPT_INSTRUCTION_FUEL);
        match item {
            Some(item) => Ok(self.run_classic_item(item, &mut load)),
            None => Ok(ClassicScriptReport {
                executed: 0,
                errors: Vec::new(),
            }),
        }
    }

    fn run_classic_item(
        &mut self,
        item: ClassicItem,
        load: &mut impl FnMut(&str) -> ClassicScriptLoad,
    ) -> ClassicScriptReport {
        if self.classic_scripts_prepared.contains(&item.slot) {
            return ClassicScriptReport {
                executed: 0,
                errors: Vec::new(),
            };
        }
        let mut errors = Vec::new();
        let source = match item.kind {
            ClassicKind::Inline(source) => source,
            ClassicKind::External(src) => match load(&src) {
                // `Inert` means the embedder did not attempt this fetch. That is
                // not the script's terminal preparation state, so a later caller
                // with a loader may still prepare it.
                ClassicScriptLoad::Inert => {
                    return ClassicScriptReport {
                        executed: 0,
                        errors,
                    };
                }
                ClassicScriptLoad::Missing => {
                    self.classic_scripts_prepared.insert(item.slot);
                    errors.push(format!("missing classic script {src}"));
                    return ClassicScriptReport {
                        executed: 0,
                        errors,
                    };
                }
                ClassicScriptLoad::Source(source) => source,
            },
        };
        self.classic_scripts_prepared.insert(item.slot);
        let executed = 1;
        if let Err(error) = self.eval(&source) {
            errors.push(error.to_string());
        }
        ClassicScriptReport { executed, errors }
    }
}

fn collect_classic_scripts(document: &Document) -> Result<Vec<ClassicItem>, DomError> {
    let mut sources = Vec::new();
    walk_classic_scripts(document, document.root(), &mut sources)?;
    Ok(sources)
}

fn walk_classic_scripts(
    document: &Document,
    node: NodeSlot,
    sources: &mut Vec<ClassicItem>,
) -> Result<(), DomError> {
    let mut child = document.first_child(node)?;
    while let Some(current) = child {
        // An HTML `<template>` element's contents run only when it is cloned.
        if document.node_type(current)? == 1 && !is_html(document, current, "template")? {
            if is_html(document, current, "script")?
                && let Some(item) = classic_source(document, current)?
            {
                sources.push(item);
            }
            walk_classic_scripts(document, current, sources)?;
        }
        child = document.next_sibling(current)?;
    }
    Ok(())
}

fn is_html(document: &Document, node: NodeSlot, name: &str) -> Result<bool, DomError> {
    Ok(document.element_local_name(node)? == name
        && document.element_namespace_uri(node)? == Some(HTML_NAMESPACE))
}

fn classic_source(document: &Document, node: NodeSlot) -> Result<Option<ClassicItem>, DomError> {
    let type_attr = document.attribute(node, "type")?.map(str::to_owned);
    if !is_classic_type(type_attr.as_deref()) {
        return Ok(None);
    }
    if let Some(src) = document.attribute(node, "src")? {
        return Ok(Some(ClassicItem {
            slot: node,
            kind: ClassicKind::External(src.to_string()),
        }));
    }
    let text = document.text_content(node)?;
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(ClassicItem {
            slot: node,
            kind: ClassicKind::Inline(text),
        }))
    }
}

fn is_classic_type(type_attr: Option<&str>) -> bool {
    let Some(raw) = type_attr else {
        return true;
    };
    let essence = raw.split(';').next().unwrap_or(raw).trim();
    if essence.is_empty() {
        return true;
    }
    if essence.eq_ignore_ascii_case("module") {
        return false;
    }
    JAVASCRIPT_MIME_TYPES
        .iter()
        .any(|mime| essence.eq_ignore_ascii_case(mime))
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use crate::{EventLoop, WindowProxy};

    type TestResult = Result<(), Box<dyn Error>>;

    #[test]
    fn element_style_merges_declarations_and_css_float() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.install_dom()?;
        window.set_document_html(
            "<!doctype html><body style=\"opacity: 0\"><div id=\"t\" style=\"color: black\"></div></body>",
        )?;
        window.eval(
            "var el = document.getElementById('t');\
             el.style.color = 'green';\
             el.style['background-color'] = 'white';\
             el.style.opacity = 1;\
             el.style.setProperty('color', 'green; width: 1px');\
             el.style.setProperty('opacity', '0.2', 'not-important');\
             document.body.style.opacity = 1;",
        )?;
        assert_eq!(
            window
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "color: green; background-color: white; opacity: 1"
        );
        assert_eq!(
            window.eval("document.body.getAttribute('style')")?.value,
            "opacity: 1"
        );
        window.eval("document.getElementById('t').style = 'float: left'")?;
        assert_eq!(
            window
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "float: left"
        );
        assert_eq!(
            window
                .eval("document.getElementById('t').style.cssFloat")?
                .value,
            "left"
        );
        Ok(())
    }

    #[test]
    fn classic_scripts_skip_non_classic_and_run_animation_frames() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.window().install_dom()?;
        event_loop.window().set_document_html(
            "<!doctype html><body>\
             <template><script>document.body.setAttribute('data-in','yes')</script></template>\
             <script src=\"nope.js\">document.body.setAttribute('data-src','yes')</script>\
             <script type=\"module\">document.body.setAttribute('data-mod','yes')</script>\
             <script type=\"text/plain\">document.body.setAttribute('data-plain','yes')</script>\
             <script type=\"text/javascript\">document.body.setAttribute('data-js','yes')</script>\
             <script type=\"text/javascript1.2\">document.body.setAttribute('data-legacy','yes')</script>\
             <script>throw new Error('stop'); document.body.setAttribute('data-later','yes')</script>\
             <script>document.body.setAttribute('data-after','yes')</script>\
             <div id=\"t\"></div>\
             <script>requestAnimationFrame(() => { requestAnimationFrame(() => {\
               document.getElementById('t').style.color = 'green';\
             }); });</script>\
             </body>",
        )?;
        let report = event_loop.window().run_classic_scripts()?;
        assert_eq!(report.executed, 5);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("stop"), "{}", report.errors[0]);
        let mut attr = |name: &str| {
            event_loop
                .window()
                .eval(&format!("document.body.getAttribute('{name}')"))
                .map(|outcome| outcome.value)
        };
        assert_eq!(attr("data-js")?, "yes");
        assert_eq!(attr("data-legacy")?, "yes");
        assert_eq!(attr("data-after")?, "yes");
        assert_eq!(attr("data-in")?, "null");
        assert_eq!(attr("data-src")?, "null");
        assert_eq!(attr("data-mod")?, "null");
        assert_eq!(attr("data-plain")?, "null");
        assert_eq!(attr("data-later")?, "null");
        event_loop.pump(4)?;
        assert_eq!(
            event_loop
                .window()
                .eval("document.getElementById('t').getAttribute('style')")?
                .value,
            "color: green"
        );
        Ok(())
    }
}
