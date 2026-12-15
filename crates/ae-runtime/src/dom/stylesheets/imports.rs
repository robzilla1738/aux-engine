//! CSS Cascade 5 §2.2. Imported rules precede local rules and inherit the
//! top-level sheet's tree scope and all ancestor media conditions.

use ae_css::stylesheet::{CssRule, ImportRule};

use super::{
    CollectedSheet, CollectedStyles, ComponentValue, Document, DomError, LinkRequest, NodeSlot,
    SheetSource, Stylesheet, StylesheetLoader, rewrite_sheet_urls,
};

// Resource limits on untrusted import graphs. A cycle check alone cannot
// bound a graph with repeated edges or a fresh URL at each level.
const MAX_DEPTH: usize = 32;
const MAX_IMPORTS: usize = 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// An import edge that did not yield a stylesheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFailure {
    /// Owner of the top-level stylesheet.
    pub element: NodeSlot,
    /// URL as written in the import rule.
    pub url: String,
    /// Why this import was skipped.
    pub reason: ImportFailureReason,
}

/// Distinct reasons an import does not contribute any rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFailureReason {
    /// Invalid or unsupported URL, or no resource from the host.
    Unavailable,
    /// This resource already occurs in its own import chain.
    Cycle,
    /// Import depth, count or aggregate byte budget exceeded.
    Limit,
    /// Layer and supports conditions need additional cascade handling.
    UnsupportedCondition,
}

/// Resolves file references without escaping the original loader root.
/// A leading slash retains server-root semantics. No scheme or authority
/// is passed off as a path inside the importing sheet's directory.
pub(super) fn file_reference(parent: Option<&str>, href: &str) -> Option<String> {
    let local = |s: &str| !s.is_empty() && !s.starts_with("//") && !s.contains([':', '\\']);
    let href = href.trim().split(['#', '?']).next()?;
    if !local(href) {
        return None;
    }
    let mut path = String::new();
    if !href.starts_with('/')
        && let Some(parent) = parent
    {
        let base = parent.trim().split(['#', '?']).next()?;
        if !local(base) {
            return None;
        }
        if let Some((dir, _)) = base.rsplit_once('/') {
            path.push_str(dir);
            path.push('/');
        }
    }
    path.push_str(href);
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let prefix = if path.starts_with('/') { "/" } else { "" };
    Some(format!("{prefix}{}", parts.join("/")))
}

#[derive(Default)]
struct ImportGraph {
    path: Vec<String>,
    count: usize,
    bytes: usize,
}

pub(super) fn expand(
    document: &Document,
    loader: &mut dyn StylesheetLoader,
    styles: &mut CollectedStyles,
) -> Result<(), DomError> {
    if !styles
        .sheets
        .iter()
        .any(|entry| !entry.sheet.imports.is_empty())
    {
        return Ok(());
    }
    let mut graph = ImportGraph::default();
    for sheet in std::mem::take(&mut styles.sheets) {
        if sheet.source == SheetSource::LinkElement
            && let Some(href) = document.attribute(sheet.element, "href")?
        {
            graph.path.push(
                loader
                    .sheet_base_url(href)
                    .unwrap_or_else(|| href.to_owned()),
            );
        }
        graph.visit(sheet, loader, styles);
        graph.path.clear();
    }
    Ok(())
}

impl ImportGraph {
    /// Spec: CSS Cascade 5 §2.2 and §6.4.4. Only leading, top-level imports
    /// are valid. A layer statement does not end the import prelude.
    fn visit(
        &mut self,
        owner: CollectedSheet,
        loader: &mut dyn StylesheetLoader,
        styles: &mut CollectedStyles,
    ) {
        for (index, rule) in owner.sheet.rules.iter().enumerate() {
            match rule {
                CssRule::LayerStatement(_) => {}
                CssRule::Unknown(at) if index == 0 && at.name.eq_ignore_ascii_case("charset") => {}
                CssRule::Import(import) => {
                    if let Err(reason) = self.load(import, &owner, loader, styles) {
                        styles.import_failures.push(ImportFailure {
                            element: owner.element,
                            url: import.url.clone(),
                            reason,
                        });
                    }
                }
                _ => break,
            }
        }
        styles.sheets.push(owner);
    }

    fn load(
        &mut self,
        import: &ImportRule,
        owner: &CollectedSheet,
        loader: &mut dyn StylesheetLoader,
        styles: &mut CollectedStyles,
    ) -> Result<(), ImportFailureReason> {
        if import.layer.is_some() || import.anonymous_layer
            || import.prelude.iter().any(|cv| matches!(cv, ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("supports")))
        {
            return Err(ImportFailureReason::UnsupportedCondition);
        }
        if self.path.len() >= MAX_DEPTH || self.count >= MAX_IMPORTS || self.bytes >= MAX_BYTES {
            return Err(ImportFailureReason::Limit);
        }
        let href = loader
            .resolve_import(self.path.last().map(String::as_str), &import.url)
            .ok_or(ImportFailureReason::Unavailable)?;
        if self.path.contains(&href) {
            return Err(ImportFailureReason::Cycle);
        }
        self.count += 1;
        let request = LinkRequest {
            element: owner.element,
            href,
            type_hint: None,
            media: import.media.clone(),
            title: None,
        };
        let text = loader
            .load(&request)
            .ok_or(ImportFailureReason::Unavailable)?;
        self.bytes = self.bytes.saturating_add(text.len());
        if self.bytes > MAX_BYTES {
            return Err(ImportFailureReason::Limit);
        }
        let sheet_url = loader.sheet_base_url(&request.href).unwrap_or(request.href);
        let mut conditions = owner.ancestor_media.clone();
        conditions.push(owner.media.clone());
        let child = CollectedSheet {
            element: owner.element,
            source: owner.source,
            host: owner.host,
            media: request.media,
            ancestor_media: conditions,
            sheet: rewrite_sheet_urls(Stylesheet::parse(&text), Some(&sheet_url), loader),
        };
        self.path.push(sheet_url);
        self.visit(child, loader, styles);
        self.path.pop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::stylesheets::{MediaEnvironment, collect_stylesheets, sheet_owners};

    #[test]
    fn imports_inherit_scope_and_media_without_becoming_list_members() -> Result<(), DomError> {
        let mut document = Document::new()?;
        document.set_document_html(
            "<style>body { color: blue }</style><div><template shadowrootmode=open>
             <style media=screen>@import 'css/base.css' print; :host { color: green }</style>
             </template></div>",
        )?;
        let mut requests = Vec::new();
        let sheets = collect_stylesheets(&document, &mut |request: &LinkRequest| {
            requests.push(request.href.clone());
            match request.href.as_str() {
                "css/base.css" => {
                    Some("@import url(../inner.css); :host { color: red }".to_owned())
                }
                "inner.css" => Some(":host { color: yellow }".to_owned()),
                _ => None,
            }
        })?;
        assert_eq!(requests, ["css/base.css", "inner.css"]);
        assert_eq!(sheets.import_failures(), []);
        let entries = sheets.sheets();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[1].ancestor_media.len(), 2);
        assert_eq!(entries[2].ancestor_media.len(), 1);
        let host = entries[3].host.ok_or(DomError::TypeMismatch)?;
        assert!(entries[1..].iter().all(|entry| entry.host == Some(host)));
        let root = document.shadow_root(host)?.ok_or(DomError::TypeMismatch)?;
        assert_eq!(sheet_owners(&document, root)?, [entries[3].element]);
        let screen = MediaEnvironment::default();
        let print = MediaEnvironment {
            media_type: "print".to_owned(),
            ..MediaEnvironment::default()
        };
        assert_eq!(sheets.sheets_matching(&screen).len(), 1);
        assert_eq!(sheets.shadow_sheets_matching(&screen)[&host].len(), 1);
        assert!(sheets.shadow_sheets_matching(&print).is_empty());
        Ok(())
    }

    #[test]
    fn cyclic_escaping_and_late_imports_never_reach_the_loader() -> Result<(), DomError> {
        let mut document = Document::new()?;
        document.set_document_html("<link rel=stylesheet href='css/base.css'>")?;
        let mut requests = Vec::new();
        let sheets = collect_stylesheets(&document, &mut |request: &LinkRequest| {
            requests.push(request.href.clone());
            Some(
                "@import './base.css'; @import '../../escape.css'; @import '//host/x.css';
                  @import 'file:///test.css'; @import 'other.css' layer(test);
                  p { color: green } @import 'late.css';"
                    .to_owned(),
            )
        })?;
        assert_eq!(requests, ["css/base.css"]);
        assert_eq!(sheets.sheets().len(), 1);
        let errors = sheets
            .import_failures()
            .iter()
            .map(|failure| failure.reason)
            .collect::<Vec<_>>();
        assert_eq!(
            errors,
            [
                ImportFailureReason::Cycle,
                ImportFailureReason::Unavailable,
                ImportFailureReason::Unavailable,
                ImportFailureReason::Unavailable,
                ImportFailureReason::UnsupportedCondition,
            ]
        );
        Ok(())
    }
}
