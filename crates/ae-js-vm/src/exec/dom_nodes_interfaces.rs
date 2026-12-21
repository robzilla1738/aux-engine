//! HTML element interface objects and per-tag prototype selection.
//!
//! Spec: WHATWG HTML §4.4 ("HTML elements" interface table), §4.13.2
//! (`Document.createElement`), and §4.13.2.1 (valid custom element names).
//! WHATWG DOM §1.4 ("create an element") picks the element interface from the
//! `(namespace, local name)` pair; the DOM bridge owns the interface objects
//! and the host reports the tree facts.
//!
//! Only interfaces the tier installs are listed here. `div`, `span`, the form
//! controls, and `HTMLUnknownElement` already have prototypes of their own in
//! [`crate::native`]; this table covers every other HTML element interface so a
//! `document.createElement` wrapper is `instanceof` its interface, its generic
//! `HTMLElement`, and `Node`.

use crate::native::{
    DOM_HTML_BUTTON_PROTO_ROOT, DOM_HTML_DIV_PROTO_ROOT, DOM_HTML_ELEMENT_PROTO_ROOT,
    DOM_HTML_FIELDSET_PROTO_ROOT, DOM_HTML_FORM_PROTO_ROOT, DOM_HTML_INPUT_PROTO_ROOT,
    DOM_HTML_OPTION_PROTO_ROOT, DOM_HTML_SELECT_PROTO_ROOT, DOM_HTML_SPAN_PROTO_ROOT,
    DOM_HTML_TEXTAREA_PROTO_ROOT,
};

/// One installed HTML element interface.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HtmlInterface {
    /// Interface name, which is also the global's property key.
    pub(crate) name: &'static str,
    /// Parent interface name; `None` chains directly to `HTMLElement`.
    pub(crate) parent: Option<&'static str>,
}

/// Installed HTML element interfaces, parents before children.
pub(crate) const HTML_INTERFACES: &[HtmlInterface] = &[
    HtmlInterface {
        name: "HTMLMediaElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLAnchorElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLAreaElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLAudioElement",
        parent: Some("HTMLMediaElement"),
    },
    HtmlInterface {
        name: "HTMLBaseElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLBodyElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLBRElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLCanvasElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDataElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDataListElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDetailsElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDialogElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDirectoryElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLDListElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLEmbedElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLFontElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLFrameElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLFrameSetElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLHeadingElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLHeadElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLHRElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLHtmlElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLIFrameElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLImageElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLLabelElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLLegendElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLLIElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLLinkElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLMapElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLMarqueeElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLMenuElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLMetaElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLMeterElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLModElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLObjectElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLOListElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLOptGroupElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLOutputElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLParagraphElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLParamElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLPictureElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLPreElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLProgressElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLQuoteElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLScriptElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLSelectedContentElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLSlotElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLSourceElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLStyleElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableCaptionElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableCellElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableColElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableRowElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTableSectionElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTemplateElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTimeElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTitleElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLTrackElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLUListElement",
        parent: None,
    },
    HtmlInterface {
        name: "HTMLVideoElement",
        parent: Some("HTMLMediaElement"),
    },
];

/// Local names whose element interface is installed under a dedicated
/// prototype elsewhere in [`crate::native`].
const SPECIALIZED_TAGS: &[(&str, &str)] = &[
    ("button", DOM_HTML_BUTTON_PROTO_ROOT),
    ("div", DOM_HTML_DIV_PROTO_ROOT),
    ("fieldset", DOM_HTML_FIELDSET_PROTO_ROOT),
    ("form", DOM_HTML_FORM_PROTO_ROOT),
    ("input", DOM_HTML_INPUT_PROTO_ROOT),
    ("option", DOM_HTML_OPTION_PROTO_ROOT),
    ("select", DOM_HTML_SELECT_PROTO_ROOT),
    ("span", DOM_HTML_SPAN_PROTO_ROOT),
    ("textarea", DOM_HTML_TEXTAREA_PROTO_ROOT),
];

/// Local names that map to an installed interface in [`HTML_INTERFACES`].
const TAG_INTERFACES: &[(&str, &str)] = &[
    ("a", "HTMLAnchorElement"),
    ("area", "HTMLAreaElement"),
    ("audio", "HTMLAudioElement"),
    ("base", "HTMLBaseElement"),
    ("blockquote", "HTMLQuoteElement"),
    ("body", "HTMLBodyElement"),
    ("br", "HTMLBRElement"),
    ("canvas", "HTMLCanvasElement"),
    ("caption", "HTMLTableCaptionElement"),
    ("col", "HTMLTableColElement"),
    ("colgroup", "HTMLTableColElement"),
    ("data", "HTMLDataElement"),
    ("datalist", "HTMLDataListElement"),
    ("del", "HTMLModElement"),
    ("details", "HTMLDetailsElement"),
    ("dialog", "HTMLDialogElement"),
    ("dir", "HTMLDirectoryElement"),
    ("dl", "HTMLDListElement"),
    ("embed", "HTMLEmbedElement"),
    ("font", "HTMLFontElement"),
    ("frame", "HTMLFrameElement"),
    ("frameset", "HTMLFrameSetElement"),
    ("h1", "HTMLHeadingElement"),
    ("h2", "HTMLHeadingElement"),
    ("h3", "HTMLHeadingElement"),
    ("h4", "HTMLHeadingElement"),
    ("h5", "HTMLHeadingElement"),
    ("h6", "HTMLHeadingElement"),
    ("head", "HTMLHeadElement"),
    ("hr", "HTMLHRElement"),
    ("html", "HTMLHtmlElement"),
    ("iframe", "HTMLIFrameElement"),
    ("img", "HTMLImageElement"),
    ("ins", "HTMLModElement"),
    ("label", "HTMLLabelElement"),
    ("legend", "HTMLLegendElement"),
    ("li", "HTMLLIElement"),
    ("link", "HTMLLinkElement"),
    ("map", "HTMLMapElement"),
    ("marquee", "HTMLMarqueeElement"),
    ("menu", "HTMLMenuElement"),
    ("meta", "HTMLMetaElement"),
    ("meter", "HTMLMeterElement"),
    ("object", "HTMLObjectElement"),
    ("ol", "HTMLOListElement"),
    ("optgroup", "HTMLOptGroupElement"),
    ("output", "HTMLOutputElement"),
    ("p", "HTMLParagraphElement"),
    ("param", "HTMLParamElement"),
    ("picture", "HTMLPictureElement"),
    ("pre", "HTMLPreElement"),
    ("progress", "HTMLProgressElement"),
    ("q", "HTMLQuoteElement"),
    ("script", "HTMLScriptElement"),
    ("selectedcontent", "HTMLSelectedContentElement"),
    ("slot", "HTMLSlotElement"),
    ("source", "HTMLSourceElement"),
    ("style", "HTMLStyleElement"),
    ("table", "HTMLTableElement"),
    ("tbody", "HTMLTableSectionElement"),
    ("td", "HTMLTableCellElement"),
    ("template", "HTMLTemplateElement"),
    ("tfoot", "HTMLTableSectionElement"),
    ("th", "HTMLTableCellElement"),
    ("thead", "HTMLTableSectionElement"),
    ("time", "HTMLTimeElement"),
    ("title", "HTMLTitleElement"),
    ("tr", "HTMLTableRowElement"),
    ("track", "HTMLTrackElement"),
    ("ul", "HTMLUListElement"),
    ("video", "HTMLVideoElement"),
];

/// Known HTML local names whose interface is the generic `HTMLElement`
/// (WHATWG HTML §4.4: the interface table lists them without a dedicated
/// interface).
const GENERIC_TAGS: &[&str] = &[
    "abbr",
    "acronym",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "bgsound",
    "big",
    "center",
    "cite",
    "code",
    "dd",
    "dfn",
    "dt",
    "em",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "i",
    "isindex",
    "kbd",
    "main",
    "mark",
    "nav",
    "nobr",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
    "rb",
    "rp",
    "rt",
    "rtc",
    "ruby",
    "s",
    "samp",
    "search",
    "section",
    "small",
    "spacer",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "tt",
    "u",
    "var",
    "wbr",
    "xmp",
];

/// Custom element names reserved by WHATWG HTML §4.13.2.1.
const RESERVED_CUSTOM_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-format",
    "font-face-name",
    "font-face-src",
    "font-face-uri",
    "missing-glyph",
];

/// The wrapper prototype root for an HTML-namespace element local name.
///
/// `Some(root)` is a known tag, a valid custom element name (`HTMLElement`), or
/// a name with a dedicated prototype; `None` means the name has no element
/// interface and the caller uses `HTMLUnknownElement.prototype` (WHATWG DOM
/// §1.4 "create an element", steps 5-7).
pub(crate) fn proto_root_for_tag(tag: &str) -> Option<&'static str> {
    for (name, root) in SPECIALIZED_TAGS {
        if *name == tag {
            return Some(root);
        }
    }
    for (name, interface) in TAG_INTERFACES {
        if *name == tag {
            return Some(interface);
        }
    }
    if GENERIC_TAGS.contains(&tag) || is_valid_custom_element_name(tag) {
        return Some(DOM_HTML_ELEMENT_PROTO_ROOT);
    }
    None
}

/// Whether `name` matches the `PotentialCustomElementName` production
/// (WHATWG HTML §4.13.2.1), excluding the reserved annotation names.
fn is_valid_custom_element_name(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut has_hyphen = false;
    for character in characters {
        if character == '-' {
            has_hyphen = true;
        } else if !is_potential_custom_element_char(character) {
            return false;
        }
    }
    has_hyphen && !RESERVED_CUSTOM_NAMES.contains(&name)
}

/// The `PCENChar` production (WHATWG HTML §4.13.2.1).
fn is_potential_custom_element_char(character: char) -> bool {
    matches!(
        character,
        '-' | '.'
            | '0'..='9'
            | '_'
            | 'a'..='z'
            | '\u{b7}'
            | '\u{c0}'..='\u{d6}'
            | '\u{d8}'..='\u{f6}'
            | '\u{f8}'..='\u{37d}'
            | '\u{37f}'..='\u{1fff}'
            | '\u{200c}'..='\u{200d}'
            | '\u{203f}'..='\u{2040}'
            | '\u{2070}'..='\u{218f}'
            | '\u{2c00}'..='\u{2fef}'
            | '\u{3001}'..='\u{d7ff}'
            | '\u{f900}'..='\u{fdcf}'
            | '\u{fdf0}'..='\u{fffd}'
            | '\u{10000}'..='\u{effff}'
    )
}

#[cfg(test)]
mod tests {
    use super::{is_valid_custom_element_name, proto_root_for_tag};

    #[test]
    fn tag_lookup_is_case_sensitive_and_covers_generic_names() {
        assert_eq!(proto_root_for_tag("h1"), Some("HTMLHeadingElement"));
        assert_eq!(proto_root_for_tag("SPAN"), None);
        assert_eq!(
            proto_root_for_tag("abbr"),
            Some(crate::native::DOM_HTML_ELEMENT_PROTO_ROOT)
        );
        assert_eq!(
            proto_root_for_tag("x-widget"),
            Some(crate::native::DOM_HTML_ELEMENT_PROTO_ROOT)
        );
        assert_eq!(proto_root_for_tag("unknown"), None);
        assert_eq!(proto_root_for_tag("font-face"), None);
    }

    #[test]
    fn custom_element_names_follow_the_grammar() {
        assert!(is_valid_custom_element_name("x-foo"));
        assert!(is_valid_custom_element_name("a-1.b_c"));
        assert!(is_valid_custom_element_name("x-ñ"));
        assert!(!is_valid_custom_element_name("x-Foo"));
        assert!(!is_valid_custom_element_name("foo"));
        assert!(!is_valid_custom_element_name("-foo"));
        assert!(!is_valid_custom_element_name("font-face"));
    }
}
