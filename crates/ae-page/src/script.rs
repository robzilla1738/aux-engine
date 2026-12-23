//! Script execution, XHTML incremental import, preload events, and interaction probes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_base::phase_trace::{self, Phase};
use ae_css::media::MediaEnvironment;
use ae_dom::{Document, DomError};
use ae_xml::{XmlEvent, XmlName, XmlNodeKind, XmlParser};

use crate::load::page_loader::PageLoader;
use crate::load::{OpenedLoader, prefetch_initial_resources, prefetch_scripts};
use crate::render::{InteractionProbe, PageView, RenderError, RenderOptions};
use crate::settle::drive_document_loop;

fn wire_window_url_and_fetch(
    event_loop: &mut ae_runtime::EventLoop,
    base: &RenderOptions,
    view: &Rc<PageView>,
) -> Result<(), RenderError> {
    let storage_runtime = ae_runtime::WebStorageRuntime::in_memory(
        ae_base::StoragePartitionId::new(0),
        ae_runtime::DEFAULT_STORAGE_QUOTA,
        ae_runtime::WEB_STORAGE_BOTTLE_QUOTA,
    );
    let storage_url = base
        .document_url
        .as_deref()
        .filter(|url| ae_url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
        .unwrap_or("about:blank");
    if let Ok(context) = storage_runtime.create_top_level_context(storage_url) {
        event_loop
            .install_web_storage(&context)
            .map_err(RenderError::Script)?;
    }
    let window = event_loop.window();
    if let Some(policy) = &base.content_security_policy {
        window.set_script_policy(crate::load::policy::script_policy(Arc::clone(policy)));
    }
    if let Some(doc_url) = &base.document_url {
        window.set_url_base(doc_url).map_err(RenderError::Script)?;
    }
    let view = Rc::clone(view);
    let fetch_view = Rc::clone(&view);
    window.set_fetch_handler(move |request| {
        let opened = fetch_view
            .opened
            .try_borrow()
            .map_err(|err| err.to_string())?;
        match &*opened {
            OpenedLoader::Net(loader) => loader.fetch_for_script(request),
            OpenedLoader::File(_) | OpenedLoader::None => {
                Err("Fetch requires a network document".to_owned())
            }
        }
    });
    window.set_module_loader(move |specifier| {
        let opened = view.opened.try_borrow().map_err(|err| err.to_string())?;
        let Some(page) = opened.as_page_ref() else {
            return Err(format!(
                "Cannot load module '{specifier}' without a page loader"
            ));
        };
        page.prefetch_module(specifier);
        page.read_script(specifier)
            .ok_or_else(|| format!("Failed to fetch module '{specifier}'"))
    });
    Ok(())
}

pub(crate) fn prepare_document_loop(
    html: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let mut event_loop = ae_runtime::EventLoop::for_document().map_err(RenderError::Script)?;
    event_loop.window().set_script_tier(base.script_tier);
    event_loop
        .window()
        .install_dom_with_view(view.clone())
        .map_err(RenderError::Script)?;
    wire_window_url_and_fetch(&mut event_loop, base, view)?;
    event_loop
        .window()
        .set_document_html(html)
        .map_err(document_load_error)?;
    drive_document_loop(event_loop, base, view, depth)
}

/// The XMLNS namespace, XML Names §3, used to recreate `xmlns` attributes.
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// The XHTML namespace, WHATWG Infra §6.
pub(crate) const XHTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";
/// The HTML namespace, for element checks (WHATWG Infra §6).
pub(crate) const HTML_NAMESPACE: &str = XHTML_NAMESPACE;

fn xml_qualified_name(name: &XmlName) -> String {
    match &name.prefix {
        Some(prefix) => format!("{prefix}:{}", name.local),
        None => name.local.clone(),
    }
}

fn insert_xml_parser_node(
    document: &mut Document,
    parents: &[NodeSlot],
    child: NodeSlot,
) -> Result<(), DomError> {
    let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
    // Parser-produced nodes go after the open element's current last child.
    // If a parser-blocking script appended nodes, they are already part of
    // that current end position rather than being skipped by a frozen marker.
    document.append_child(parent, child)?;
    Ok(())
}

fn append_xml_parser_text(
    document: &mut Document,
    parents: &mut [NodeSlot],
    data: &str,
) -> Result<(), DomError> {
    if data.is_empty() {
        return Ok(());
    }
    let parent = parents.last().copied().ok_or(DomError::InvalidState)?;
    if let Some(neighbor) = document.last_child(parent)?
        && document.node_type(neighbor)? == 3
    {
        let mut merged = document.text_content(neighbor)?;
        merged.push_str(data);
        document.set_text_content(neighbor, &merged)?;
        return Ok(());
    }
    let text = document.create_text(data)?;
    insert_xml_parser_node(document, parents, text)?;
    Ok(())
}

/// Imports XHTML incrementally and runs each parser-inserted classic script at
/// its end tag.
///
/// Spec: WHATWG HTML §4.12.1 and §13.2. A parser-inserted classic script is
/// parser-blocking. XHTML uses the XML tokenizer rather than the HTML tree
/// builder, but XML does not move the script's execution behind the rest of
/// the document. This importer therefore interleaves tree construction and
/// evaluation. Processing instructions have no `ae-dom` node kind and remain
/// skipped, as in the batch XML importer.
#[allow(clippy::too_many_lines)]
fn import_xhtml_incrementally(
    xhtml: &str,
    event_loop: &mut ae_runtime::EventLoop,
    document_ref: &ae_runtime::dom::DocumentRef,
    opened: &RefCell<OpenedLoader>,
) -> Result<ae_runtime::ClassicScriptReport, RenderError> {
    let mut parser = XmlParser::new(xhtml);
    let root = {
        let document = document_ref.borrow();
        document.root()
    };
    let mut parents = vec![root];
    let mut source_cursor = 0usize;
    let mut report = ae_runtime::ClassicScriptReport {
        executed: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    while let Some(event) = parser
        .next_event()
        .map_err(|error| RenderError::Xml(error.to_string()))?
    {
        match event {
            XmlEvent::StartElement { .. } => {
                let source = loop {
                    source_cursor += 1;
                    if source_cursor >= parser.document().node_count() {
                        return Err(RenderError::Xml(
                            "XML parser tree is missing a start element".to_owned(),
                        ));
                    }
                    if parser.document().node_kind(source_cursor) == Some(XmlNodeKind::Element) {
                        break parser
                            .document()
                            .element(source_cursor)
                            .cloned()
                            .ok_or_else(|| {
                                RenderError::Xml("XML parser tree element is unreadable".to_owned())
                            })?;
                    }
                };
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let element = document
                    .create_element_ns_uri(
                        source.name.namespace.as_deref(),
                        &xml_qualified_name(&source.name),
                    )
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                for attribute in &source.attributes {
                    document
                        .set_attribute_ns(
                            element,
                            attribute.name.namespace.as_deref(),
                            &xml_qualified_name(&attribute.name),
                            &attribute.value,
                        )
                        .map_err(|error| RenderError::Xml(error.to_string()))?;
                }
                for (prefix, namespace) in &source.namespace_declarations {
                    let name = match prefix {
                        Some(prefix) => format!("xmlns:{prefix}"),
                        None => "xmlns".to_owned(),
                    };
                    document
                        .set_attribute_ns(
                            element,
                            Some(XMLNS_NAMESPACE),
                            &name,
                            namespace.as_deref().unwrap_or(""),
                        )
                        .map_err(|error| RenderError::Xml(error.to_string()))?;
                }
                insert_xml_parser_node(&mut document, &parents, element)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                drop(document);
                parents.push(element);
            }
            XmlEvent::EndElement { name } => {
                let Some(closed) = parents.pop() else {
                    return Err(RenderError::Xml(
                        "XML import stack underflowed at an end tag".to_owned(),
                    ));
                };
                if name.local == "script" && name.namespace.as_deref() == Some(XHTML_NAMESPACE) {
                    publish_window_named_elements(event_loop.window(), &mut report.errors);
                    let item = event_loop
                        .window()
                        .run_classic_script_element_with(closed, |src| {
                            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
                        })
                        .map_err(RenderError::Script)?;
                    report.executed += item.executed;
                    report.skipped += item.skipped;
                    report.errors.extend(item.errors);
                }
            }
            XmlEvent::Text(data) | XmlEvent::Cdata(data) => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                append_xml_parser_text(&mut document, &mut parents, &data)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::Comment(data) => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let comment = document
                    .create_comment(&data)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                insert_xml_parser_node(&mut document, &parents, comment)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::Doctype {
                name,
                public_id,
                system_id,
            } => {
                let mut document = document_ref
                    .try_borrow_mut()
                    .map_err(|_| RenderError::Xml("XML document is already borrowed".to_owned()))?;
                let doctype = document
                    .create_document_type(
                        &name,
                        public_id.as_deref().unwrap_or(""),
                        system_id.as_deref().unwrap_or(""),
                    )
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
                insert_xml_parser_node(&mut document, &parents, doctype)
                    .map_err(|error| RenderError::Xml(error.to_string()))?;
            }
            XmlEvent::ProcessingInstruction { .. }
            | XmlEvent::StartDocument
            | XmlEvent::EndDocument => {}
        }
    }
    Ok(report)
}

/// Parses XHTML incrementally in the live document so parser-inserted classic
/// scripts observe exactly the tree available at their end tag, then gives the
/// document the same load-event, nested-frame, and animation-frame lifecycle
/// as a text/html document.
pub(crate) fn prepare_xhtml_document_loop(
    xhtml: &str,
    base: &RenderOptions,
    view: &Rc<PageView>,
    depth: usize,
) -> Result<(ae_runtime::EventLoop, ae_runtime::ClassicScriptReport), RenderError> {
    let document = Document::new().map_err(RenderError::Html)?;
    let mut event_loop = ae_runtime::EventLoop::for_document().map_err(RenderError::Script)?;
    event_loop.window().set_script_tier(base.script_tier);
    event_loop
        .window()
        .install_xml_document_with_view(document, "application/xhtml+xml", view.clone())
        .map_err(RenderError::Script)?;
    wire_window_url_and_fetch(&mut event_loop, base, view)?;
    let document_ref = event_loop
        .window()
        .document_ref()
        .ok_or_else(|| RenderError::Xml("installed XHTML document is missing".to_owned()))?;
    let mut streaming = {
        let _parse_span = phase_trace::span(Phase::Parse);
        import_xhtml_incrementally(xhtml, &mut event_loop, &document_ref, &view.opened)?
    };
    let (event_loop, mut post_parse) = drive_document_loop(event_loop, base, view, depth)?;
    streaming.executed += post_parse.executed;
    streaming.errors.append(&mut post_parse.errors);
    Ok((event_loop, streaming))
}
/// Prepares classic scripts that `load` handlers, timers, or frame callbacks
/// connected, using the same page loader as parser-inserted scripts.
pub(crate) fn run_dynamic_scripts(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    scripts: &mut ae_runtime::ClassicScriptReport,
) -> Result<(), RenderError> {
    if let Some(document) = event_loop.window().document()
        && let Some(loader) = opened.borrow_mut().as_page()
    {
        let _ = prefetch_scripts(&document, loader);
    }
    let dynamic = event_loop
        .window()
        .run_pending_all_scripts_with(|src| {
            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
        })
        .map_err(RenderError::Script)?;
    scripts.executed += dynamic.executed;
    scripts.skipped += dynamic.skipped;
    scripts.errors.extend(dynamic.errors);
    Ok(())
}

/// What a `<link rel="preload">` destination needs from the page loader.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PreloadKind {
    Script,
    Style,
    Bytes,
}

/// Fires `load` on connected `<link rel="preload|modulepreload">` elements
/// once their destination resource has been fetched successfully.
///
/// Spec: WHATWG HTML §4.6.7.12 (`rel=preload`) and §4.6.7.9
/// (`rel=modulepreload`): when the linked resource finishes loading, queue a
/// task to fire the element's `load` event. Pages use that event to release a
/// `reftest-wait` class or begin work that depends on the asset.
pub(crate) fn fire_preload_link_loads(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    errors: &mut Vec<String>,
    seen: &mut HashSet<NodeSlot>,
) {
    let mut candidates = Vec::new();
    {
        let Some(document) = event_loop.window().document() else {
            return;
        };
        let collected = document.visit_shadow_including_elements(|slot, _| {
            if !document
                .element_local_name(slot)?
                .eq_ignore_ascii_case("link")
                || document.element_namespace_uri(slot)? != Some(XHTML_NAMESPACE)
            {
                return Ok(());
            }
            let Some(rel) = document.attribute(slot, "rel")? else {
                return Ok(());
            };
            let mut is_preload = false;
            let mut is_modulepreload = false;
            let mut is_stylesheet = false;
            for token in rel.split_ascii_whitespace() {
                if token.eq_ignore_ascii_case("stylesheet") {
                    is_stylesheet = true;
                } else if token.eq_ignore_ascii_case("modulepreload") {
                    is_preload = true;
                    is_modulepreload = true;
                } else if token.eq_ignore_ascii_case("preload") {
                    is_preload = true;
                }
            }
            if !is_preload || is_stylesheet || seen.contains(&slot) {
                return Ok(());
            }
            let Some(href) = document
                .attribute(slot, "href")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
            else {
                return Ok(());
            };
            let destination = document
                .attribute(slot, "as")?
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let kind = if is_modulepreload || destination == "script" {
                PreloadKind::Script
            } else if destination == "style" {
                PreloadKind::Style
            } else {
                PreloadKind::Bytes
            };
            candidates.push((slot, href, kind));
            Ok(())
        });
        if let Err(error) = collected {
            errors.push(error.to_string());
            return;
        }
    }
    for (slot, href, kind) in candidates {
        if !seen.insert(slot) {
            continue;
        }
        let loaded = opened
            .borrow()
            .as_page_ref()
            .is_some_and(|loader| match kind {
                PreloadKind::Script => loader.read_script(&href).is_some(),
                PreloadKind::Style => loader.read_text(&href).is_some(),
                PreloadKind::Bytes => loader.read_bytes(&href).is_some(),
            });
        if !loaded {
            continue;
        }
        let connected = event_loop
            .window()
            .document()
            .is_some_and(|document| document.is_connected(slot).unwrap_or(false));
        if !connected {
            continue;
        }
        publish_window_named_elements(event_loop.window(), errors);
        if let Err(error) = event_loop.window().fire_element_load(slot) {
            errors.push(error.to_string());
        }
    }
}
const PROBE_SCROLL_AND_LINKS_JS: &str = r"(function () {
  var errors = [];
  var scrollStart = Math.round(Number(window.scrollY) || 0);
  try {
    if (typeof window.scrollTo === 'function') window.scrollTo(0, 200);
  } catch (e) { errors.push(String(e)); }
  var scrollAfter = Math.round(Number(window.scrollY) || 0);
  var links = [];
  try {
    links = Array.prototype.slice.call(document.querySelectorAll('a[href]'));
  } catch (e) { errors.push(String(e)); }
  var validLinks = 0;
  for (var j = 0; j < links.length; j++) {
    var href = String(links[j].href || '');
    if (href && href.indexOf('javascript:') !== 0) validLinks++;
  }
  return [scrollStart, scrollAfter, links.length, validLinks, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

const PROBE_FOCUS_JS: &str = r"(function () {
  var errors = [];
  var focusables = [];
  try {
    focusables = Array.prototype.slice.call(
      document.querySelectorAll('a[href],button,input,select,textarea,summary,[tabindex]')
    );
  } catch (e) { errors.push(String(e)); }
  var focused = 0;
  for (var i = 0; i < focusables.length && i < 16; i++) {
    try {
      var el = focusables[i];
      if (!el.disabled && typeof el.focus === 'function') {
        el.focus();
        if (document.activeElement === el) focused++;
      }
    } catch (e) { errors.push(String(e)); }
  }
  return [focusables.length, focused, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

const PROBE_CLICK_COUNT_JS: &str = r"(function () {
  try {
    return String(document.querySelectorAll('button,summary,input[type=checkbox],input[type=radio],[role=button]').length);
  } catch (e) { return '0'; }
})()";

const PROBE_FORMS_JS: &str = r"(function () {
  var errors = [];
  var forms = [];
  try {
    forms = Array.prototype.slice.call(
      document.querySelectorAll('input:not([type=checkbox]):not([type=radio]):not([type=submit]):not([type=button]):not([type=hidden]),textarea,select')
    );
  } catch (e) { errors.push(String(e)); }
  var updated = 0;
  for (var m = 0; m < forms.length && m < 8; m++) {
    try {
      var field = forms[m];
      if (field.disabled) continue;
      if (field.tagName && field.tagName.toLowerCase() === 'select') {
        if (field.options && field.options.length > 0) {
          var nextIdx = field.options.length > 1 ? 1 : 0;
          field.selectedIndex = nextIdx;
          if (typeof Event === 'function') field.dispatchEvent(new Event('change', { bubbles: true }));
          updated++;
        }
      } else {
        field.value = 'aux-probe';
        if (typeof Event === 'function') {
          field.dispatchEvent(new Event('input', { bubbles: true }));
          field.dispatchEvent(new Event('change', { bubbles: true }));
        }
        if (field.value === 'aux-probe') updated++;
      }
    } catch (e) { errors.push(String(e)); }
  }
  return [forms.length, updated, errors.length].join('|')
    + (errors.length ? '\n' + errors.join('\n') : '');
})()";

/// Bounded bytecode instruction fuel granted per user-gesture phase of the
/// post-load interaction probe.
///
/// Spec: WHATWG HTML §8.1.7 — each user interaction (scroll, focus, click,
/// form input) runs as a separate event-loop task with its own microtask
/// checkpoint rather than sharing one cumulative fuel slice across dozens of
/// synthetic interactions.
const INTERACTION_PROBE_INSTRUCTION_FUEL: u64 = 40_000_000;

/// Wall-clock ceiling for the entire post-load interaction probe so a
/// pathological page handler cannot stall headless rendering.
const INTERACTION_PROBE_WALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

fn eval_probe_phase(
    event_loop: &mut ae_runtime::EventLoop,
    script: &str,
    probe: &mut InteractionProbe,
) -> Option<(Vec<String>, Vec<String>)> {
    event_loop
        .window()
        .set_instruction_fuel(INTERACTION_PROBE_INSTRUCTION_FUEL);
    let eval = match event_loop.window().eval(script) {
        Ok(outcome) => outcome.value,
        Err(error) => {
            probe.post_interaction_errors += 1;
            probe.probe_error_messages.push(error.to_string());
            return None;
        }
    };
    let mut lines = eval.lines();
    let Some(summary) = lines.next() else {
        probe.post_interaction_errors += 1;
        probe
            .probe_error_messages
            .push("empty probe output".to_owned());
        return None;
    };
    let cols = summary.split('|').map(str::to_owned).collect();
    let errs = lines.map(str::to_owned).collect();
    Some((cols, errs))
}

pub(crate) fn run_interaction_probe(event_loop: &mut ae_runtime::EventLoop) -> InteractionProbe {
    let mut probe = InteractionProbe::default();
    let started = std::time::Instant::now();
    let deadline = Some(started + INTERACTION_PROBE_WALL_BUDGET);
    event_loop.window().set_task_deadline(deadline);
    event_loop.window().set_eval_deadline(deadline);

    if let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_SCROLL_AND_LINKS_JS, &mut probe)
        && cols.len() == 5
    {
        probe.scroll_start_y = cols[0].parse().unwrap_or(0);
        probe.scroll_after_y = cols[1].parse().unwrap_or(0);
        probe.link_count = cols[2].parse().unwrap_or(0);
        probe.valid_link_hrefs = cols[3].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[4].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_FOCUS_JS, &mut probe)
        && cols.len() == 3
    {
        probe.focusable_count = cols[0].parse().unwrap_or(0);
        probe.focused_count = cols[1].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[2].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, _)) = eval_probe_phase(event_loop, PROBE_CLICK_COUNT_JS, &mut probe)
        && let Some(count) = cols.first().and_then(|s| s.parse::<usize>().ok())
    {
        probe.clickable_count = count;
        for idx in 0..count.min(8) {
            if started.elapsed() >= INTERACTION_PROBE_WALL_BUDGET {
                break;
            }
            let click_script = format!(
                "(function () {{\
                  var list = document.querySelectorAll('button,summary,input[type=checkbox],input[type=radio],[role=button]');\
                  var ctl = list[{idx}];\
                  if (!ctl || ctl.disabled || typeof ctl.click !== 'function') return '0|0';\
                  try {{ ctl.click(); return '1|0'; }} catch (e) {{ return '0|1\\n' + String(e); }}\
                }})()"
            );
            if let Some((c, errs)) = eval_probe_phase(event_loop, &click_script, &mut probe)
                && c.len() == 2
            {
                probe.clicked_count += c[0].parse::<usize>().unwrap_or(0);
                probe.post_interaction_errors += c[1].parse::<usize>().unwrap_or(0);
                probe.probe_error_messages.extend(errs);
            }
        }
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET
        && let Some((cols, errs)) = eval_probe_phase(event_loop, PROBE_FORMS_JS, &mut probe)
        && cols.len() == 3
    {
        probe.form_controls_probed = cols[0].parse().unwrap_or(0);
        probe.form_controls_updated = cols[1].parse().unwrap_or(0);
        probe.post_interaction_errors += cols[2].parse::<usize>().unwrap_or(0);
        probe.probe_error_messages.extend(errs);
    }

    if started.elapsed() < INTERACTION_PROBE_WALL_BUDGET {
        event_loop
            .window()
            .set_instruction_fuel(INTERACTION_PROBE_INSTRUCTION_FUEL);
        match event_loop.pump(1) {
            Ok(_) => {
                if let Some(msg) = event_loop.last_exception() {
                    probe.post_interaction_errors += 1;
                    probe.probe_error_messages.push(msg.to_owned());
                }
            }
            Err(error) => {
                probe.post_interaction_errors += 1;
                probe.probe_error_messages.push(error.to_string());
            }
        }
    }
    event_loop.window().set_task_deadline(None);
    event_loop.window().set_eval_deadline(None);
    probe
}

pub(crate) fn run_scripts(
    event_loop: &mut ae_runtime::EventLoop,
    opened: &RefCell<OpenedLoader>,
    media: &MediaEnvironment,
    early_errors: &mut Vec<String>,
) -> Result<ae_runtime::ClassicScriptReport, RenderError> {
    // Spec: WHATWG HTML §13.2.5 (speculative resource prefetch) & §4.12.1 —
    // prefetch external scripts, stylesheets, preload hints, and initial images
    // in one parallel wave into the loader cache so ordered script execution
    // and the subsequent style/layout pass read from RAM instead of stalling
    // sequentially on network round-trips.
    if let Some(document) = event_loop.window().document()
        && let Some(loader) = opened.borrow_mut().as_page()
    {
        let _ = prefetch_initial_resources(&document, media, loader);
    }
    let mut scripts = event_loop
        .window()
        .run_all_scripts_with(|src| {
            load_classic_script(opened.borrow_mut().as_page().as_deref(), src)
        })
        .map_err(RenderError::Script)?;
    early_errors.append(&mut scripts.errors);
    scripts.errors.clone_from(early_errors);
    Ok(scripts)
}

/// Records a failure of [`WINDOW_NAMED_ELEMENTS`] without failing the page.
pub(crate) fn publish_window_named_elements(
    window: &mut ae_runtime::WindowProxy,
    errors: &mut Vec<String>,
) {
    if let Err(error) = window.eval(ae_runtime::WINDOW_NAMED_ELEMENTS) {
        errors.push(error.to_string());
    }
}

/// Engine implementation hooks for the WPT `testdriver-vendor.js`
/// extension point. The vendored file in an offline corpus is intentionally
/// empty. `testdriver.js` installs passive manual-mode defaults before this
/// file runs, so the hooks deliberately replace the operations this headless
/// automation host implements.
const TESTDRIVER_VENDOR_HOOKS: &str = r#"
;(function () {
  if (!window.test_driver) {
    return;
  }
  var internal = window.test_driver_internal = window.test_driver_internal || {};
  internal.in_automation = true;
  internal.click = function (element) {
    if (!element || typeof element.click !== "function") {
      return Promise.reject(new Error("element click intercepted error"));
    }
    element.click();
    return Promise.resolve();
  };
})();
"#;

fn is_testdriver_vendor_script(src: &str) -> bool {
    let normalized = src.replace('\\', "/");
    normalized == "testdriver-vendor.js" || normalized.ends_with("/resources/testdriver-vendor.js")
}

fn load_classic_script(
    loader: Option<&dyn PageLoader>,
    src: &str,
) -> ae_runtime::ClassicScriptLoad {
    let Some(loader) = loader else {
        return ae_runtime::ClassicScriptLoad::Inert;
    };
    match loader.read_script(src) {
        Some(mut source) => {
            if is_testdriver_vendor_script(src) {
                source.push_str(TESTDRIVER_VENDOR_HOOKS);
            }
            ae_runtime::ClassicScriptLoad::Source(source)
        }
        None if loader.resolve_key(src).is_some() => ae_runtime::ClassicScriptLoad::Missing,
        None => ae_runtime::ClassicScriptLoad::Inert,
    }
}
/// A parse failure stays [`RenderError::Html`]. A realm failure is the script host.
fn document_load_error(error: ae_runtime::RuntimeError) -> RenderError {
    match error {
        ae_runtime::RuntimeError::Dom(error) => RenderError::Html(error),
        ae_runtime::RuntimeError::Realm(error) => {
            RenderError::Script(ae_runtime::RuntimeError::Realm(error))
        }
    }
}
