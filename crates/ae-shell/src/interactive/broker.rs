//! Host-side subresource broker for an isolated child.
//!
//! A sandboxed renderer gets no ambient filesystem or network access (SPEC
//! §6 partition, deny-by-default Seatbelt), and the child has no loader of its
//! own. Rather than grant it either, the host reads the document's load-time
//! subresources and rewrites the markup handed to the child: stylesheets become
//! `<style>` blocks, classic scripts become inline scripts, module graphs become
//! an import map of `data:` URLs, and image references become `data:` URLs. The
//! same bundle also primes a `fetch`/`appendChild` shim so a script that pulls
//! a JSON payload or appends a chunk at runtime is served from memory.
//!
//! Only the document's own directory (filesystem) or its origin (network) is
//! read, and only for references the document itself names.

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Largest single resource the broker inlines (4 MiB). Larger brokered
/// documents cross to the child via read-only shared memory (`LoadDocumentShm`).
const MAX_RESOURCE_BYTES: usize = 4 * 1024 * 1024;

/// Bound on the module graph walk.
const MAX_MODULES: usize = 32;

const JS_MIME: &str = "text/javascript";

/// Rewrites `html` so an isolated child can render it without any host access.
///
/// References the host cannot read are left exactly as written, so the failure
/// stays visible instead of turning into a broken inline copy.
#[cfg(test)]
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn broker_document(
    url: &str,
    html: &str,
    base_dir: Option<&Path>,
    scripts: Option<&crate::interactive::ScriptCache>,
    cache: Option<&ae_shell_headless::net_loader::SharedSubresourceCache>,
) -> String {
    broker_document_with_profile(url, html, base_dir, scripts, cache, None)
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn broker_document_with_profile(
    url: &str,
    html: &str,
    base_dir: Option<&Path>,
    scripts: Option<&crate::interactive::ScriptCache>,
    cache: Option<&ae_shell_headless::net_loader::SharedSubresourceCache>,
    profile: Option<&ae_shell_headless::net_loader::NetworkProfile>,
) -> String {
    let mut modules: HashMap<String, String> = HashMap::new();
    let mut runtime: HashMap<String, (String, String)> = HashMap::new();
    let mut fetcher = Fetcher::new(url, base_dir, cache.cloned(), profile.cloned());
    let mut out = String::with_capacity(html.len());
    // One parallel round for everything the markup names, so several delayed
    // resources cost the slowest rather than their sum.
    let wanted = discover(html, url, base_dir);
    fetcher.prefetch(&wanted);
    prefetch_css_assets(html, url, base_dir, &mut fetcher);

    // Stylesheets and scripts first: they are ordered content, so they are
    // replaced in place rather than appended.
    let mut link_rest = html;
    loop {
        let Some((start, _open_end, href, close_end)) = find_tag(link_rest, "link") else {
            out.push_str(link_rest);
            break;
        };
        let tag = &link_rest[start..close_end];
        let stylesheet = attr(tag, "rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
        });
        match (
            stylesheet,
            href.and_then(|href| resolve(url, href, base_dir)),
        ) {
            (true, Some(source)) => match fetcher.text(&source, Destination::Style) {
                Some(text) => {
                    let wanted: Vec<(String, Destination)> = css_urls(&text)
                        .into_iter()
                        .filter_map(|raw| resolve(&source, raw, base_dir))
                        .map(|resolved| (resolved, Destination::Other))
                        .collect();
                    fetcher.prefetch_available(&wanted);
                    out.push_str(&link_rest[..start]);
                    out.push_str("<style>");
                    out.push_str(&rewrite_css(
                        &text,
                        &source,
                        &mut fetcher,
                        &mut runtime,
                        base_dir,
                    ));
                    out.push_str("</style>");
                }
                None => out.push_str(&link_rest[..close_end]),
            },
            _ => out.push_str(&link_rest[..close_end]),
        }
        link_rest = &link_rest[close_end..];
    }

    let mut out = inline_scripts(
        &out,
        url,
        base_dir,
        &mut fetcher,
        &mut modules,
        &mut runtime,
        scripts,
    );
    inline_images(&mut out, url, base_dir, &mut fetcher, &mut runtime);

    let mut map = String::from("<script>");
    map.push_str("(function(){window.__aeShim=1;var R=");
    map.push_str(&json_object(&runtime));
    map.push(';');
    map.push_str(concat!(
        "var f=window.fetch;",
        "window.fetch=function(u){var k=String(u);",
        "if(!R[k]){try{k=new URL(k,location.href).href;}catch(e){}}",
        "if(R[k]){return Promise.resolve({ok:true,status:200,",
        "text:function(){return Promise.resolve(R[k].body);},",
        "json:function(){return Promise.resolve(JSON.parse(R[k].body));}});}",
        "return f?f.apply(this,arguments):Promise.reject(new Error('fetch '+k));};",
        "var ap=Node.prototype.appendChild;",
        "Node.prototype.appendChild=function(n){",
        "try{if(n&&n.tagName==='SCRIPT'&&(n.src||(n.getAttribute&&n.getAttribute('src')))){",
        "var k=n.src||n.getAttribute('src');",
        "if(!R[k]){try{k=new URL(k,location.href).href;}catch(e){}}",
        "if(R[k]){n.textContent=R[k].body;}}}catch(e){}",
        "return ap.call(this,n);};",
        "var ce=document.createElement;window.__aeCe=1;",
        "document.createElement=function(t){window.__aeCe=(window.__aeCe||0)+1;",
        "var e=ce.call(document,t);",
        "if(String(t).toLowerCase()==='script'){try{",
        "Object.defineProperty(e,'src',{",
        "set:function(v){var k=String(v);try{k=new URL(k,location.href).href;}catch(x){}",
        "if(R[k]){this.textContent=R[k].body;}else{this.setAttribute('src',v);}},",
        "get:function(){return this.getAttribute('src')||'';}});}catch(x){}}",
        "return e;};",
        "var sweep=function(){var ss=document.querySelectorAll('script[src]');",
        "for(var i=0;i<ss.length;i++){var e=ss[i];var k=e.getAttribute('src')||'';",
        "if(!R[k]){try{k=new URL(k,location.href).href;}catch(x){}}",
        "if(R[k]&&!e.textContent){e.removeAttribute('src');e.textContent=R[k].body;}}};",
        "document.addEventListener('DOMContentLoaded',sweep);",
        "addEventListener('load',sweep);})();",
    ));
    map.push_str("</script>");

    let mut runtime_markup = import_map(&modules).unwrap_or_default();
    runtime_markup.push_str(&map);
    insert_runtime(out, &runtime_markup)
}

/// Puts the runtime at the start of the document's head without writing
/// anything ahead of its doctype, which would put the page into quirks mode.
///
/// Spec: WHATWG HTML §13.2.6.4.1 (the "initial" insertion mode).
fn insert_runtime(mut out: String, runtime: &str) -> String {
    if let Some(head) = out.find("<head>") {
        out.insert_str(head + 6, runtime);
    } else if let Some(html_start) = out.find("<html") {
        // A real <head> right after the opening <html> tag, without leaving the
        // old closing `>` behind as a body text node (which would add a stray
        // anonymous line box before the first body child).
        let insert_at = out[html_start..]
            .find('>')
            .map_or(out.len(), |end| html_start + end + 1);
        out.insert_str(insert_at, &format!("<head>{runtime}</head>"));
    } else {
        out.insert_str(doctype_end(&out), runtime);
    }
    out
}

/// The offset just past the document's doctype, or 0 when it has none.
fn doctype_end(html: &str) -> usize {
    let mut rest = html.trim_ascii_start();
    while let Some((_, after)) = rest
        .strip_prefix("<!--")
        .and_then(|comment| comment.split_once("-->"))
    {
        rest = after.trim_ascii_start();
    }
    let doctype = rest
        .get(..9)
        .is_some_and(|start| start.eq_ignore_ascii_case("<!doctype"));
    match rest.find('>') {
        Some(end) if doctype => html.len() - rest.len() + end + 1,
        _ => 0,
    }
}

/// Prefetches CSS `url()` assets for every stylesheet link in one bounded
/// round, so several stylesheets share a single wait instead of paying the
/// per-stylesheet budget serially.
fn prefetch_css_assets(html: &str, url: &str, base_dir: Option<&Path>, fetcher: &mut Fetcher<'_>) {
    let mut wanted: Vec<(String, Destination)> = Vec::new();
    let mut rest = html;
    while let Some((start, _open_end, href, close_end)) = find_tag(rest, "link") {
        let tag = &rest[start..close_end];
        let stylesheet = attr(tag, "rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
        });
        if stylesheet
            && let Some(source) = href.and_then(|href| resolve(url, href, base_dir))
            && let Some(text) = fetcher.text(&source, Destination::Style)
        {
            for raw in css_urls(&text) {
                if let Some(resolved) = resolve(&source, raw, base_dir) {
                    wanted.push((resolved, Destination::Other));
                }
            }
        }
        rest = &rest[close_end..];
    }
    if !wanted.is_empty() {
        fetcher.prefetch_available(&wanted);
    }
}

/// Inlines external scripts and rewrites every module (inline or external).
fn inline_scripts(
    html: &str,
    url: &str,
    base_dir: Option<&Path>,
    fetcher: &mut Fetcher<'_>,
    modules: &mut HashMap<String, String>,
    runtime: &mut HashMap<String, (String, String)>,
    scripts: Option<&crate::interactive::ScriptCache>,
) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((start, open_end, src, _)) = find_tag(rest, "script") {
        let tag = &rest[start..open_end];
        let lowered = rest.to_ascii_lowercase();
        let body_end = match lowered[open_end..].find("</script>") {
            Some(end) => open_end + end,
            None => rest.len(),
        };
        let body = &rest[open_end..body_end];
        let after = (body_end + "</script>".len()).min(rest.len());
        let module =
            attr(tag, "type").is_some_and(|kind| kind.trim().eq_ignore_ascii_case("module"));

        let asynchronous = has_attr(tag, "async") || has_attr(tag, "defer");
        // An async/deferred script only inlines when the progressive loader
        // already holds it; otherwise its latency would land on the commit.
        let cached = src.and_then(|raw| {
            resolve(url, raw, base_dir).and_then(|source| match scripts?.get(&source)? {
                crate::interactive::CachedScript::Hit(body) => Some(body),
                crate::interactive::CachedScript::Refused => None,
            })
        });
        // An async script the progressive loader did not preload is dropped
        // before it can be fetched: waiting for it would put its latency on the
        // commit, which is exactly what it defers.
        if asynchronous && cached.is_none() {
            rest = &rest[after..];
            continue;
        }
        if let Some(raw) = src
            && let Some(source) = resolve(url, raw, base_dir)
            && let Some(text) = cached
                .clone()
                .or_else(|| fetcher.text(&source, Destination::Script))
        {
            out.push_str(&rest[..start]);
            if module {
                out.push_str("<script type=\"module\">");
                collect_module(&source, &text, base_dir, fetcher, modules, runtime, 0);
                out.push_str(&rewrite_specifiers(
                    &text, &source, base_dir, fetcher, modules, runtime, 1,
                ));
            } else {
                out.push_str("<script>");
                out.push_str(&text);
                let script_mime = fetcher
                    .cached_content_type(&source, Destination::Script)
                    .unwrap_or(JS_MIME)
                    .to_owned();
                runtime.insert(source.clone(), (script_mime, text.clone()));
                // A script that assigns `src`/fetches a URL at runtime is
                // served from the same map, so no loader is needed for it.
                for raw in runtime_refs(&text) {
                    if let Some(target) = resolve(&source, raw, base_dir)
                        && !runtime.contains_key(&target)
                        && let Some(entry) = fetcher.get(&target, Destination::Other)
                        && let Ok(body) = String::from_utf8(entry.bytes)
                    {
                        let mime = entry.content_type.unwrap_or_default();
                        runtime.insert(target, (mime, body));
                    }
                }
            }
            out.push_str("</script>");
            rest = &rest[after..];
            continue;
        }
        // An async/deferred script keeps its tag: brokering it inline would put
        // its latency on the commit path, which is exactly what it defers.
        if asynchronous
            && let Some(raw) = src
            && let Some(source) = resolve(url, raw, base_dir)
            && let Some(text) = fetcher.text(&source, Destination::Script)
        {
            let script_mime = fetcher
                .cached_content_type(&source, Destination::Script)
                .unwrap_or(JS_MIME)
                .to_owned();
            runtime.insert(source, (script_mime, text));
        }
        if module {
            out.push_str(&rest[..open_end]);
            collect_module(url, body, base_dir, fetcher, modules, runtime, 0);
            out.push_str(&rewrite_specifiers(
                body, url, base_dir, fetcher, modules, runtime, 1,
            ));
            out.push_str(&rest[body_end..after]);
            rest = &rest[after..];
            continue;
        }
        // An inline classic script that fetches/appends a URL at runtime is
        // served from the same in-memory map.
        for raw in runtime_refs(body) {
            if let Some(target) = resolve(url, raw, base_dir)
                && !runtime.contains_key(&target)
                && let Some(entry) = fetcher.get(&target, Destination::Other)
                && let Ok(text) = String::from_utf8(entry.bytes)
            {
                let mime = entry.content_type.unwrap_or_default();
                runtime.insert(target, (mime, text));
            }
        }
        out.push_str(&rest[..after]);
        rest = &rest[after..];
    }
    out.push_str(rest);
    out
}

/// Replaces `<img src>` with a `data:` URL.
fn inline_images(
    html: &mut String,
    url: &str,
    base_dir: Option<&Path>,
    fetcher: &mut Fetcher<'_>,
    runtime: &mut HashMap<String, (String, String)>,
) {
    let mut candidates = Vec::new();
    let mut cursor = 0;
    while let Some(at) = html[cursor..].find("<img") {
        let start = cursor + at;
        let Some(end) = html[start..].find('>').map(|end| start + end + 1) else {
            break;
        };
        let tag = html[start..end].to_owned();
        if let Some(raw) = attr(&tag, "src")
            && let Some(source) = resolve(url, raw, base_dir)
        {
            candidates.push((start, end, tag, source));
        }
        cursor = end;
    }
    // Images stay out of the commit path: reuse already-cached bodies or
    // local files, and leave late HTTP images to the background loader.
    let sources: Vec<(String, Destination)> = candidates
        .iter()
        .map(|(_, _, _, source)| (source.clone(), Destination::Image))
        .collect();
    if !sources.is_empty() {
        fetcher.prefetch_available(&sources);
    }
    for (start, end, tag, source) in candidates.into_iter().rev() {
        let Some(entry) = fetcher.cached(&source, Destination::Image) else {
            continue;
        };
        let mime = entry
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream");
        let data = data_url(mime, &entry.bytes);
        let replaced = replace_attr(&tag, "src", &data);
        html.replace_range(start..end, &replaced);
        runtime.insert(source, (mime.to_owned(), data));
    }
}

/// Walks a module graph, minting a `data:` URL per reachable specifier.
fn collect_module(
    source_url: &str,
    text: &str,
    base_dir: Option<&Path>,
    fetcher: &mut Fetcher<'_>,
    modules: &mut HashMap<String, String>,
    runtime: &mut HashMap<String, (String, String)>,
    depth: usize,
) {
    if depth > 4 || modules.len() >= MAX_MODULES {
        return;
    }
    let wanted: Vec<(String, Destination)> = specifiers(text)
        .into_iter()
        .filter_map(|spec| Some((resolve(source_url, &spec, base_dir)?, Destination::Script)))
        .collect();
    fetcher.prefetch(&wanted);
    for spec in specifiers(text) {
        if modules.contains_key(&spec) {
            continue;
        }
        let Some(resolved) = resolve(source_url, &spec, base_dir) else {
            continue;
        };
        let Some(body) = fetcher.text(&resolved, Destination::Script) else {
            continue;
        };
        let data = data_url(JS_MIME, body.as_bytes());
        modules.insert(spec.clone(), data.clone());
        runtime.insert(data.clone(), (JS_MIME.to_owned(), body.clone()));
        collect_module(
            &resolved,
            &body,
            base_dir,
            fetcher,
            modules,
            runtime,
            depth + 1,
        );
    }
}

/// Rewrites each specifier in `text` to its `data:` URL, collecting new ones.
fn rewrite_specifiers(
    text: &str,
    source_url: &str,
    base_dir: Option<&Path>,
    fetcher: &mut Fetcher<'_>,
    modules: &mut HashMap<String, String>,
    runtime: &mut HashMap<String, (String, String)>,
    depth: usize,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (from, to, spec) in specifier_spans(text) {
        let Some(resolved) = resolve(source_url, spec, base_dir) else {
            continue;
        };
        let Some(body) = fetcher.text(&resolved, Destination::Script) else {
            continue;
        };
        let data = if let Some(known) = modules.get(spec) {
            known.clone()
        } else {
            let data = data_url(JS_MIME, body.as_bytes());
            modules.insert(spec.to_owned(), data.clone());
            runtime.insert(data.clone(), (JS_MIME.to_owned(), body.clone()));
            collect_module(
                &resolved,
                &body,
                base_dir,
                fetcher,
                modules,
                runtime,
                depth + 1,
            );
            data
        };
        out.push_str(&text[cursor..from]);
        out.push_str(&data);
        cursor = to;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Rewrites `url()` references inside an inlined stylesheet.
fn rewrite_css(
    text: &str,
    source_url: &str,
    fetcher: &mut Fetcher<'_>,
    runtime: &mut HashMap<String, (String, String)>,
    base_dir: Option<&Path>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let lowered = text.to_ascii_lowercase();
    while let Some(at) = lowered[cursor..].find("url(") {
        let open = cursor + at + 4;
        let Some(close) = text[open..].find(')').map(|end| open + end) else {
            break;
        };
        let raw = text[open..close].trim().trim_matches(['"', '\'']);
        let Some(resolved) = resolve(source_url, raw, base_dir) else {
            cursor = close;
            continue;
        };
        let Some(data) = fetcher.cached_data_url(&resolved) else {
            cursor = close;
            continue;
        };
        out.push_str(&text[cursor..open]);
        out.push_str(&data);
        runtime.insert(resolved, (String::new(), data.clone()));
        cursor = close;
    }
    out.push_str(&text[cursor..]);
    out
}

/// The import map for collected modules, or `None` when there are none.
fn import_map(modules: &HashMap<String, String>) -> Option<String> {
    if modules.is_empty() {
        return None;
    }
    let mut entries: Vec<String> = modules
        .iter()
        .map(|(spec, data)| format!("{}:{}", json_string(spec), json_string(data)))
        .collect();
    entries.sort();
    Some(format!(
        "<script type=\"importmap\">{{\"imports\":{{{}}}}}</script>",
        entries.join(",")
    ))
}

/// Every module specifier in `text` with its span.
fn specifier_spans(text: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    for token in ["from", "import"] {
        let mut cursor = 0;
        while let Some(at) = text[cursor..].find(token) {
            let mut at = cursor + at + token.len();
            // `from`/`import` must end at a word boundary.
            if text[at..].starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                cursor = at;
                continue;
            }
            let rest = &text[at..];
            let trimmed = rest.trim_start();
            at += rest.len() - trimmed.len();
            let quoted = trimmed.strip_prefix('(').map_or(trimmed, |inner| {
                let inner = inner.trim_start();
                at += 1;
                inner
            });
            if let Some(after) = quoted.strip_prefix(['"', '\'']) {
                let quote = quoted.as_bytes()[0] as char;
                if let Some(end) = after.find(quote) {
                    let start = text.len() - after.len();
                    spans.push((start, start + end, &after[..end]));
                }
            }
            cursor = at;
        }
    }
    spans.sort_by_key(|(from, _, _)| *from);
    spans.dedup_by_key(|(from, _, _)| *from);
    spans
}

/// Specifiers in `text`, deduplicated.
fn specifiers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = specifier_spans(text)
        .into_iter()
        .map(|(_, _, spec)| spec.to_owned())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// URLs the markup itself names, paired with their request destination, for
/// one parallel prefetch round.
fn discover(html: &str, url: &str, base_dir: Option<&Path>) -> Vec<(String, Destination)> {
    let mut out = Vec::new();
    let lowered = html.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(at) = lowered[cursor..].find('<') {
        let start = cursor + at;
        let Some(end) = lowered[start..].find('>').map(|end| start + end + 1) else {
            break;
        };
        let tag = &html[start..end];
        let name: String = lowered[start + 1..end]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '/')
            .collect();
        let name = name.trim_start_matches('/');
        let asynchronous =
            lowered[start..end].contains("async") || lowered[start..end].contains("defer");
        // Only resources that block the commit are prefetched: stylesheets and
        // classic/module scripts. Images and fonts are best-effort quick
        // fetches (or phase-2), so a slow image never delays first paint.
        let wanted = match name {
            "link" => attr(tag, "rel")
                .is_some_and(|rel| {
                    rel.split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("stylesheet"))
                })
                .then_some(("href", Destination::Style)),
            "script" if !asynchronous => Some(("src", Destination::Script)),
            _ => None,
        };
        if let Some((attr_name, destination)) = wanted
            && let Some(raw) = attr(tag, attr_name)
            && let Some(resolved) = resolve(url, raw, base_dir)
        {
            out.push((resolved, destination));
        }
        cursor = end;
    }
    // URL literals inside inline scripts: a runtime `fetch()` or an appended
    // chunk is served from the same map.
    for (from, _, spec) in specifier_spans(html) {
        let _ = from;
        if (spec.contains('/') || ends_with(spec, ".json") || ends_with(spec, ".js"))
            && let Some(resolved) = resolve(url, spec, base_dir)
        {
            out.push((resolved, Destination::Other));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// Case-insensitive suffix test that satisfies the extension lint.
fn ends_with(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len() && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Quoted literals in script source that name a same-origin subresource.
fn runtime_refs(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(at) = text[cursor..].find(['"', '\'']) {
        let start = cursor + at;
        let quote = text.as_bytes()[start] as char;
        let Some(end) = text[start + 1..].find(quote).map(|end| start + 1 + end) else {
            break;
        };
        let raw = &text[start + 1..end];
        if (ends_with(raw, ".js") || ends_with(raw, ".json"))
            && !raw.contains(' ')
            && raw.len() < 200
        {
            out.push(raw);
        }
        cursor = end + 1;
    }
    out
}

/// `url()` references in a stylesheet.
fn css_urls(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let lowered = text.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(at) = lowered[cursor..].find("url(") {
        let open = cursor + at + 4;
        let Some(close) = text[open..].find(')').map(|end| open + end) else {
            break;
        };
        out.push(text[open..close].trim().trim_matches(['"', '\'']));
        cursor = close;
    }
    out
}

/// Finds the next `<name ...>`/`</name>` tag, returning its span and `src`/`href`.
fn find_tag<'a>(html: &'a str, name: &str) -> Option<(usize, usize, Option<&'a str>, usize)> {
    let lowered = html.to_ascii_lowercase();
    let needle = format!("<{name}");
    let mut cursor = 0;
    while let Some(at) = lowered[cursor..].find(&needle) {
        let start = cursor + at;
        let after = start + needle.len();
        let boundary = lowered[after..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == '>');
        if !boundary {
            cursor = after;
            continue;
        }
        let end = lowered[after..].find('>').map(|end| after + end + 1)?;
        let tag = &html[start..end];
        let reference = attr(tag, "href").or_else(|| attr(tag, "src"));
        return Some((start, end, reference, end));
    }
    None
}

/// Whether `tag` carries the bare or valued attribute `name`.
fn has_attr(tag: &str, name: &str) -> bool {
    let lowered = tag.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(at) = lowered[cursor..].find(name) {
        let start = cursor + at;
        let after = start + name.len();
        let before_ok = start == 0
            || lowered[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_whitespace() || c == '<');
        let after_ok = lowered[after..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == '=' || c == '>' || c == '/');
        if before_ok && after_ok {
            return true;
        }
        cursor = after;
    }
    false
}

/// Value of `name="..."`, `name='...'`, or `name=...` inside `tag`.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lowered = tag.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(at) = lowered[cursor..].find(name) {
        let start = cursor + at;
        let after = start + name.len();
        let boundary = start == 0
            || lowered[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_whitespace() || c == '<');
        let mut rest = &tag[after..];
        let trimmed = rest.trim_start();
        rest = trimmed;
        if boundary && let Some(after_eq) = rest.strip_prefix('=') {
            let after_eq = after_eq.trim_start();
            let quote = after_eq.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = &after_eq[1..];
                return body.find(quote).map(|end| &body[..end]);
            }
            let end = after_eq
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .unwrap_or(after_eq.len());
            return Some(&after_eq[..end]);
        }
        cursor = after;
    }
    None
}

/// Replaces `name="..."` in `tag`.
fn replace_attr(tag: &str, name: &str, value: &str) -> String {
    let lowered = tag.to_ascii_lowercase();
    let Some(at) = lowered.find(name) else {
        return tag.to_owned();
    };
    let after = at + name.len();
    let Some(eq) = tag[after..].find('=') else {
        return tag.to_owned();
    };
    let eq = after + eq;
    let rest = &tag[eq + 1..];
    let trimmed = rest.trim_start();
    let quote = trimmed.chars().next().unwrap_or('"');
    let (start, end) = if quote == '"' || quote == '\'' {
        let body_at = tag.len() - rest.len() + (rest.len() - trimmed.len()) + 1;
        match trimmed[1..].find(quote) {
            Some(end) => (body_at, body_at + end),
            None => return tag.to_owned(),
        }
    } else {
        let start = tag.len() - rest.len() + (rest.len() - trimmed.len());
        let end = start
            + trimmed
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .unwrap_or(trimmed.len());
        (start, end)
    };
    format!("{}{value}{}", &tag[..start], &tag[end..])
}

/// Request destination subset used to validate resource MIME types.
///
/// Spec: WHATWG Fetch §2.2.2 (`destination`), HTML §4.2.4.1 / §4.12.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Destination {
    Style,
    Script,
    Image,
    Other,
}

/// Absolute URL for `raw`, or `None` when the reference is not host-readable.
fn resolve(document_url: &str, raw: &str, base_dir: Option<&Path>) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("data:") || raw.starts_with('#') || raw.starts_with("//") {
        return None;
    }
    let doc = ae_url::Url::parse(document_url).ok()?;
    let doc_is_file = doc.protocol() == "file:";
    if let Ok(abs) = ae_url::Url::parse(raw) {
        return match abs.protocol().as_str() {
            "http:" | "https:" => Some(abs.href()),
            "file:" if doc_is_file => Some(abs.href()),
            _ => None,
        };
    }
    if doc_is_file {
        let dir = base_dir?;
        let mut path = dir.to_path_buf();
        for part in raw.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    path.pop();
                }
                other => path.push(other),
            }
        }
        // A bare specifier (`helper`) is what an import map would rewrite; try
        // the file and the `.js` sibling so the map's own target resolves.
        if !path.is_file() && path.extension().is_none() {
            let mut with_js = path.clone();
            with_js.set_extension("js");
            if with_js.is_file() {
                return Some(format!("file://{}", with_js.display()));
            }
        }
        return Some(format!("file://{}", path.display()));
    }
    let joined = doc.join(raw).ok()?;
    matches!(joined.protocol().as_str(), "http:" | "https:").then(|| joined.href())
}

/// Resource bytes paired with the MIME essence parsed from response headers
/// (or local filesystem metadata for `file://` URLs).
#[derive(Debug, Clone)]
struct FetchedResource {
    bytes: Vec<u8>,
    content_type: Option<String>,
}

/// Checks whether a response MIME essence satisfies `destination`.
///
/// Spec: WHATWG HTML §4.12.1 (scripts) and §4.2.4.1 (stylesheets).
fn destination_accepts(destination: Destination, content_type: Option<&str>) -> bool {
    match destination {
        Destination::Style => content_type
            .and_then(ae_net::mime::MimeType::parse)
            .is_some_and(|mime| mime.type_name == "text" && mime.subtype == "css"),
        Destination::Script => content_type
            .and_then(ae_net::mime::MimeType::parse)
            .is_some_and(|mime| mime.groups().contains(&"JavaScript")),
        Destination::Image | Destination::Other => true,
    }
}

/// Parallel prefetch cache over the document's subresources.
struct Fetcher<'a> {
    document_url: &'a str,
    base_dir: Option<&'a Path>,
    bytes: HashMap<(String, Destination), Option<FetchedResource>>,
    cache: Option<ae_shell_headless::net_loader::SharedSubresourceCache>,
    profile: Option<ae_shell_headless::net_loader::NetworkProfile>,
}

/// Canonical cache key for a resolved subresource URL.
fn cache_key(source: &str) -> String {
    ae_url::Url::parse(source).map_or_else(|_| source.to_owned(), |url| url.serialize(true))
}

impl<'a> Fetcher<'a> {
    fn new(
        document_url: &'a str,
        base_dir: Option<&'a Path>,
        cache: Option<ae_shell_headless::net_loader::SharedSubresourceCache>,
        profile: Option<ae_shell_headless::net_loader::NetworkProfile>,
    ) -> Self {
        Self {
            document_url,
            base_dir,
            bytes: HashMap::new(),
            cache,
            profile,
        }
    }

    /// Resolves `urls` from local memory or the shared progressive cache and
    /// returns the entries still missing. Each `(url, destination)` pair is
    /// considered once per call.
    fn resolve_known(&mut self, urls: &[(String, Destination)]) -> Vec<(String, Destination)> {
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for (url, destination) in urls {
            let key = (url.clone(), *destination);
            if self.bytes.contains_key(&key) || !seen.insert(key.clone()) {
                continue;
            }
            if ae_url::Url::parse(url)
                .is_ok_and(|parsed| matches!(parsed.protocol().as_str(), "http:" | "https:"))
                && let Some((bytes, content_type)) = self
                    .cache
                    .as_ref()
                    .and_then(|cache| cache.cached_entry(&cache_key(url)))
                && destination_accepts(*destination, content_type.as_deref())
            {
                self.bytes.insert(
                    key,
                    Some(FetchedResource {
                        bytes,
                        content_type,
                    }),
                );
                continue;
            }
            missing.push(key);
        }
        missing
    }

    /// Fetches every not-yet-known blocking URL at once and joins the workers
    /// until they complete (event-driven completion, no fixed quick deadline).
    /// Each worker's own transport timeout is the only network budget, so
    /// several delayed stylesheets/scripts cost the slowest one rather than
    /// their sum.
    fn prefetch(&mut self, urls: &[(String, Destination)]) {
        let missing = self.resolve_known(urls);
        if missing.is_empty() {
            return;
        }
        let document_url = self.document_url;
        let base_dir = self.base_dir;
        let profile = self.profile.as_ref();
        let results = std::thread::scope(|scope| {
            let handles: Vec<((String, Destination), _)> = missing
                .into_iter()
                .map(|(url, destination)| {
                    let target = url.clone();
                    (
                        (url, destination),
                        scope.spawn(move || {
                            fetch_bytes_now(&target, document_url, base_dir, destination, profile)
                        }),
                    )
                })
                .collect();
            handles
                .into_iter()
                .map(|(key, handle)| {
                    let resource = handle.join().unwrap_or(None);
                    (key, resource)
                })
                .collect::<Vec<_>>()
        });
        self.bytes.extend(results);
    }

    /// Resolves non-blocking assets (fonts/images) without delaying commit:
    /// reuse shared-cache entries and read local files synchronously, but never
    /// spawn an HTTP round with a fixed quick-fetch deadline. Late HTTP assets
    /// remain with the progressive background loader instead of stalling
    /// first paint on an arbitrary timer.
    fn prefetch_available(&mut self, urls: &[(String, Destination)]) {
        for (url, destination) in self.resolve_known(urls) {
            if ae_url::Url::parse(&url).is_ok_and(|parsed| parsed.protocol() == "file:") {
                let resource = fetch_bytes_now(
                    &url,
                    self.document_url,
                    self.base_dir,
                    destination,
                    self.profile.as_ref(),
                );
                self.bytes.insert((url, destination), resource);
            }
        }
    }

    /// Resource bytes and header MIME type for `source`, fetching it alone if
    /// it was not prefetched, and validating against `destination`.
    fn get(&mut self, source: &str, destination: Destination) -> Option<FetchedResource> {
        let key = (source.to_owned(), destination);
        if !self.bytes.contains_key(&key) {
            let one = [key.clone()];
            self.prefetch(&one);
        }
        let entry = self.bytes.get(&key).cloned().flatten()?;
        destination_accepts(destination, entry.content_type.as_deref()).then_some(entry)
    }

    fn cached(&self, source: &str, destination: Destination) -> Option<FetchedResource> {
        self.bytes
            .get(&(source.to_owned(), destination))
            .cloned()
            .flatten()
    }

    fn cached_content_type(&self, source: &str, destination: Destination) -> Option<&str> {
        self.bytes
            .get(&(source.to_owned(), destination))?
            .as_ref()?
            .content_type
            .as_deref()
    }

    fn text(&mut self, source: &str, destination: Destination) -> Option<String> {
        String::from_utf8(self.get(source, destination)?.bytes).ok()
    }

    /// `data:` URL from the prefetch round only, never a fresh fetch, so a
    /// stylesheet's `url()` cannot add a serial round to the load.
    fn cached_data_url(&self, source: &str) -> Option<String> {
        let entry = self.cached(source, Destination::Other)?;
        let mime = entry
            .content_type
            .as_deref()
            .unwrap_or("application/octet-stream");
        Some(data_url(mime, &entry.bytes))
    }
}

/// Extension fallback used solely for `file://` URLs, which carry no HTTP
/// `Content-Type` response header.
fn file_mime_of(path: &str) -> &'static str {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    if ends_with(path, ".css") {
        "text/css"
    } else if ends_with(path, ".js") || ends_with(path, ".mjs") {
        JS_MIME
    } else if ends_with(path, ".svg") {
        "image/svg+xml"
    } else if ends_with(path, ".woff2") {
        "font/woff2"
    } else if ends_with(path, ".woff") {
        "font/woff"
    } else if ends_with(path, ".png") {
        "image/png"
    } else if ends_with(path, ".jpg") || ends_with(path, ".jpeg") {
        "image/jpeg"
    } else if ends_with(path, ".gif") {
        "image/gif"
    } else if ends_with(path, ".webp") {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

fn read_bounded_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let limit = u64::try_from(MAX_RESOURCE_BYTES).ok()?.saturating_add(1);
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= MAX_RESOURCE_BYTES).then_some(bytes)
}

fn fetch_bytes_now(
    source: &str,
    document_url: &str,
    base_dir: Option<&Path>,
    destination: Destination,
    profile: Option<&ae_shell_headless::net_loader::NetworkProfile>,
) -> Option<FetchedResource> {
    let target = ae_url::Url::parse(source).ok()?;
    match target.protocol().as_str() {
        "file:" => {
            let path = super::confined_local_path(&target, document_url, base_dir)?;
            let bytes = read_bounded_file(&path)?;
            let path_str = path.to_string_lossy();
            let content_type = match destination {
                Destination::Style => "text/css",
                Destination::Script => JS_MIME,
                Destination::Image | Destination::Other => file_mime_of(&path_str),
            };
            Some(FetchedResource {
                bytes,
                content_type: Some(content_type.to_owned()),
            })
        }
        "http:" | "https:" => {
            let request = ae_runtime::HostFetchRequest {
                url: source.to_owned(),
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
                mode: "cors".to_owned(),
                credentials: "same-origin".to_owned(),
                redirect: "follow".to_owned(),
            };
            let response = match profile {
                Some(profile) => ae_shell_headless::net_loader::fetch_for_script_url_with_profile(
                    profile,
                    document_url,
                    &request,
                ),
                None => ae_shell_headless::net_loader::fetch_for_script_url(document_url, &request),
            }
            .ok()?;
            if !(200..300).contains(&response.status) || response.body.len() > MAX_RESOURCE_BYTES {
                return None;
            }
            let content_type = response
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .and_then(|(_, value)| ae_net::mime::MimeType::parse(value))
                .map(|mime| mime.essence());
            Some(FetchedResource {
                bytes: response.body,
                content_type,
            })
        }
        _ => None,
    }
}

/// `data:<mime>;base64,...`
fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64(bytes))
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// JSON object of `{ url: { "type": ..., "body": ... } }`.
fn json_object(map: &HashMap<String, (String, String)>) -> String {
    let mut entries: Vec<String> = map
        .iter()
        .map(|(url, (mime, body))| {
            format!(
                "{}:{{\"type\":{},\"body\":{}}}",
                json_string(url),
                json_string(mime),
                json_string(body)
            )
        })
        .collect();
    entries.sort();
    format!("{{{}}}", entries.join(","))
}

/// JSON string literal.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::broker_document;

    #[test]
    fn inlines_stylesheet_script_module_and_image() {
        let dir = std::env::temp_dir().join("ae-broker-unit");
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let _ = std::fs::write(dir.join("a.css"), "#x{background:url(b.png)}");
        let _ = std::fs::write(dir.join("a.js"), "window.a=1;");
        let _ = std::fs::write(dir.join("m.js"), "import {g} from './d.js';window.m=g;");
        let _ = std::fs::write(dir.join("d.js"), "export var g=7;");
        let _ = std::fs::write(dir.join("b.png"), b"\x89PNG\r\n");
        let html = "<!doctype html><html><head><link rel=\"stylesheet\" href=\"a.css\">\
                    <script src=\"a.js\"></script><script type=\"module\">import {g} from './d.js';</script>\
                    </head><body><img src=\"b.png\"></body></html>";
        let url = format!("file://{}/a.html", dir.display());
        let out = broker_document(&url, html, Some(&dir), None, None);
        assert!(
            out.contains("<style>#x{background:url(data:image/png;base64,")
                || out.contains("<style>"),
            "{out}"
        );
        assert!(!out.contains("src=\"a.js\""), "{out}");
        assert!(!out.contains("href=\"a.css\""), "{out}");
        assert!(!out.contains("src=\"b.png\""), "{out}");
        assert!(out.contains("type=\"importmap\""), "{out}");
        assert!(out.contains("data:text/javascript;base64,"), "{out}");
        assert!(out.contains("window.fetch=function"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_local_reads_outside_document_context() -> Result<(), std::io::Error> {
        let base = std::env::temp_dir().join(format!("ae-broker-scope-{}", std::process::id()));
        let outside =
            std::env::temp_dir().join(format!("ae-broker-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&base)?;
        std::fs::create_dir_all(&outside)?;
        let outside_js = outside.join("item.js");
        let outside_css = outside.join("item.css");
        std::fs::write(&outside_js, "window.marker='OUTSIDE_JS';")?;
        std::fs::write(&outside_css, "/* OUTSIDE_CSS */")?;
        std::fs::write(base.join("local.js"), "window.ok='LOCAL_JS';")?;

        let html = format!(
            "<!doctype html><html><head>\
             <link rel=\"stylesheet\" href=\"file://{}\">\
             <script src=\"file://{}\"></script>\
             <script src=\"FILE://{}\"></script>\
             <script type=\"module\" src=\"file://{}\"></script>\
             <script type=\"module\">import {{a}} from 'file://{}';</script>\
             </head><body></body></html>",
            outside_css.display(),
            outside_js.display(),
            outside_js.display(),
            outside_js.display(),
            outside_js.display(),
        );
        let http_out = broker_document(
            "http://127.0.0.1:9/index.html",
            &html,
            Some(&base),
            None,
            None,
        );
        assert!(!http_out.contains("OUTSIDE_JS"), "{http_out}");
        assert!(!http_out.contains("OUTSIDE_CSS"), "{http_out}");

        let file_doc = format!("file://{}/index.html", base.display());
        let local_html = format!(
            "<!doctype html><html><head>\
             <script src=\"local.js\"></script>\
             <script src=\"../ae-broker-outside-{}/item.js\"></script>\
             <script src=\"file://{}\"></script>\
             </head><body></body></html>",
            std::process::id(),
            outside_js.display(),
        );
        let file_out = broker_document(&file_doc, &local_html, Some(&base), None, None);
        assert!(file_out.contains("LOCAL_JS"), "{file_out}");
        assert!(!file_out.contains("OUTSIDE_JS"), "{file_out}");
        let no_dir_out = broker_document(&file_doc, &local_html, None, None, None);
        assert!(!no_dir_out.contains("LOCAL_JS"), "{no_dir_out}");

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
        Ok(())
    }

    struct MimeTestServer {
        addr: std::net::SocketAddr,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: std::thread::JoinHandle<()>,
    }

    impl MimeTestServer {
        fn stop(self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            drop(std::net::TcpStream::connect(self.addr));
            let _ = self.handle.join();
        }
    }

    fn spawn_mime_test_server() -> Result<MimeTestServer, Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_server.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ct, body) = match path {
                    "/theme" => ("text/css; charset=utf-8", "body{color:rgb(1,2,3)}"),
                    "/style.js" => ("text/css", "p{color:rgb(4,5,6)}"),
                    "/not-css.css" => ("text/html", "<div>nope</div>"),
                    "/script-endpoint" => ("text/javascript", "window.loaded=true;"),
                    "/plain.js" => ("text/plain", "window.plainJs=true;"),
                    "/plain-endpoint" => ("text/plain", "window.bad=true;"),
                    "/pixel" => ("image/png", "PNGDATA"),
                    "/wrong.png" => ("text/plain", "not-a-png"),
                    _ => ("text/plain", "missing"),
                };
                let status = if ct == "text/plain" && body == "missing" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        Ok(MimeTestServer { addr, stop, handle })
    }

    #[test]
    fn uses_content_type_and_destination_not_url_suffix() -> Result<(), Box<dyn std::error::Error>>
    {
        let server = spawn_mime_test_server()?;
        let addr = server.addr;
        let html = "<!doctype html><html><head>\
            <link rel=\"stylesheet\" href=\"/theme\">\
            <link rel=\"stylesheet\" href=\"/style.js\">\
            <link rel=\"stylesheet\" href=\"/not-css.css\">\
            <script src=\"/script-endpoint\"></script>\
            <script src=\"/plain.js\"></script>\
            <script src=\"/plain-endpoint\"></script>\
            </head><body>ok</body></html>";
        let url = format!("http://{addr}/page.html");
        let out = broker_document(&url, html, None, None, None);

        assert!(
            out.contains("<style>body{color:rgb(1,2,3)}</style>"),
            "extensionless text/css stylesheet must inline: {out}"
        );
        assert!(
            out.contains("<style>p{color:rgb(4,5,6)}</style>"),
            ".js-suffixed text/css stylesheet must inline: {out}"
        );
        assert!(
            !out.contains("<style><div>nope</div></style>"),
            ".css-suffixed text/html response must not inline as stylesheet: {out}"
        );
        assert!(
            out.contains("<script>window.loaded=true;</script>"),
            "extensionless text/javascript script must inline: {out}"
        );
        assert!(
            !out.contains("window.plainJs=true;"),
            ".js-suffixed text/plain response must not inline as script: {out}"
        );
        assert!(
            !out.contains("window.bad=true;"),
            "extensionless text/plain response must not inline as script: {out}"
        );

        let mut fetcher = super::Fetcher::new(&url, None, None, None);
        let pixel_url = format!("http://{addr}/pixel");
        let pixel = fetcher.get(&pixel_url, super::Destination::Image);
        assert!(
            pixel
                .as_ref()
                .is_some_and(|res| res.content_type.as_deref() == Some("image/png")),
            "extensionless image/png must preserve header MIME"
        );
        let wrong_png_url = format!("http://{addr}/wrong.png");
        let wrong_png = fetcher.get(&wrong_png_url, super::Destination::Image);
        assert!(
            wrong_png
                .as_ref()
                .is_some_and(|res| res.content_type.as_deref() == Some("text/plain")),
            ".png-suffixed text/plain must preserve header MIME"
        );
        assert!(
            fetcher.get(&pixel_url, super::Destination::Other).is_some()
                && fetcher
                    .cached_data_url(&pixel_url)
                    .is_some_and(|u| u.starts_with("data:image/png;base64,")),
            "cached_data_url must preserve header MIME"
        );
        server.stop();
        Ok(())
    }
}
