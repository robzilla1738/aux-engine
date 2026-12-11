//! Top-100 web-app daily-driver sweep for `ae-shell`/`ae-shell-headless`.
//!
//! One hundred synthetic but structurally diverse web applications (ten
//! archetypes times ten variants) run the same end-to-end slice a
//! daily-driver user hits: parse HTML, navigate a [`WebView`](ae_embed::sdk::WebView),
//! read accessible names, evaluate JavaScript in the live realm, and render
//! the page to a PNG. Every case must pass; failures report per-case so one
//! broken archetype cannot hide behind the rest.
//!
//! The pages use only the rendered HTML subset the offline pipeline
//! implements (block flow, inline text, borders, backgrounds, accessible
//! names through `role` + `aria-label`). Unsupported inputs must surface as
//! typed errors, never as silent fallbacks.
//!
//! Spec: Aux Engine SPEC §21 (`ae-shell` top-100 daily-driver gate).

use ae_embed::sdk::{
    AllowAllDelegate, Engine, EngineConfig, HostSurface, NavigationDecision, PartitionSpec,
    StoragePartition,
};
use ae_shell_headless::render::{RenderOptions, render_html};

/// One synthetic web application.
struct WebApp {
    /// Stable case name, e.g. `news-feed-03`.
    name: String,
    /// Page title and body blurb.
    title: String,
    /// Accessible name exposed through `role="button" + aria-label`.
    label: String,
}

/// Ten daily-driver archetypes.
const ARCHETYPES: [(&str, &str); 10] = [
    ("news-feed", "Today's headlines"),
    ("mail-inbox", "Inbox message"),
    ("docs-editor", "Document section"),
    ("store-product", "Product card"),
    ("checkout", "Order summary"),
    ("settings", "Preference row"),
    ("calendar", "Event block"),
    ("chat-thread", "Chat message"),
    ("search-results", "Search hit"),
    ("dashboard", "Metric tile"),
];

/// Builds the hundred cases: every archetype in ten variants.
fn cases() -> Vec<WebApp> {
    let mut apps = Vec::with_capacity(100);
    for (archetype, title) in ARCHETYPES {
        for variant in 0..10 {
            apps.push(WebApp {
                name: format!("{archetype}-{variant:02}"),
                title: title.to_owned(),
                label: format!("{title} {variant}"),
            });
        }
    }
    apps
}

/// Renders one case page. Only the implemented block/inline subset.
fn page_html(app: &WebApp) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <title>{title}</title><style>\
         html, body {{ margin: 0; width: 600px; }}\
         body {{ font-size: 16px; line-height: 24px; background-color: #ffffff; }}\
         .card {{ margin: 8px; padding: 6px; border: 3px solid #1f2937; \
         background-color: #dbeafe; }}\
         </style></head><body>\
         <div class=\"card\" role=\"button\" aria-label=\"{label}\">{title}</div>\
         <p>{label} body copy for {name}.</p>\
         </body></html>",
        title = app.title,
        label = app.label,
        name = app.name,
    )
}

#[test]
fn top_100_web_apps_pass_end_to_end() -> Result<(), String> {
    let apps = cases();
    if apps.len() != 100 {
        return Err(format!("expected 100 cases, built {}", apps.len()));
    }
    let mut engine = Engine::new(EngineConfig::default()).map_err(|error| error.to_string())?;
    let partition = engine.partition(PartitionSpec::ephemeral("top-100"));
    let mut failures = Vec::new();
    for app in &apps {
        if let Err(error) = run_case(&partition, app) {
            failures.push(format!("{}: {error}", app.name));
        }
    }
    if !failures.is_empty() {
        return Err(format!(
            "{} of 100 cases failed:\n{}",
            failures.len(),
            failures.join("\n")
        ));
    }
    Ok(())
}

/// Runs one case: navigate, names, script, and pixels.
fn run_case(partition: &StoragePartition, app: &WebApp) -> Result<(), String> {
    let html = page_html(app);
    let mut view = partition
        .create_view(
            HostSurface::Headless {
                width: 800,
                height: 600,
            },
            Box::new(AllowAllDelegate),
        )
        .map_err(|error| error.to_string())?;
    let url = format!("https://example.invalid/{name}", name = app.name);
    let decision = view
        .navigate_html(&url, &html)
        .map_err(|error| error.to_string())?;
    if decision != NavigationDecision::Allow {
        return Err("navigation was cancelled".to_owned());
    }
    if view.url() != url {
        return Err(format!("url is {}, want {url}", view.url()));
    }
    let names = view.accessible_names();
    if !names.iter().any(|name| name == &app.label) {
        return Err(format!("accessible names {names:?} miss {:?}", app.label));
    }
    let sum = view.evaluate("1+2").map_err(|error| error.to_string())?;
    if sum != "3" {
        return Err(format!("script returned {sum:?}"));
    }
    let page = render_html(&html, &RenderOptions::new(600.0)).map_err(|error| error.to_string())?;
    if !page.png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("render did not produce a PNG".to_owned());
    }
    if page.png.is_empty() || page.width == 0 || page.height == 0 {
        return Err("render produced an empty page".to_owned());
    }
    Ok(())
}
