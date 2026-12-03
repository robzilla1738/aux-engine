//! Zero-side-effect fast fragment parser for common innerHTML-shaped input.
//!
//! The scanner validates the complete token stream before any DOM node is constructed. If input
//! is outside the proven-simple subset, no mutation has occurred and control falls back to the
//! full WHATWG tree builder.

use ae_base::NodeSlot;

use crate::dom::{AttrNamespace, Attribute, HtmlDocument, Namespace};
use crate::tokenizer::{RawAttribute, TagToken, Token, Tokenizer};
use crate::tree_builder::{HtmlParseResult, HtmlParserFailure, parse_fragment};

const SIMPLE_CONTAINERS: &[&str] = &[
    "b", "big", "code", "div", "em", "font", "i", "s", "small", "span", "strike", "strong", "sub",
    "sup", "tt", "u",
];
const SIMPLE_VOIDS: &[&str] = &["br", "hr", "img", "input", "wbr"];

/// Output of [`HtmlFastPathParser::parse_fragment`].
#[derive(Debug)]
pub struct FastPathParseResult {
    /// Parse output, identical in tree shape to the full tree-builder result.
    pub result: HtmlParseResult,
    /// Whether the specialized path was used. `false` means input was rejected before DOM mutation.
    pub used_fast_path: bool,
}

/// Stateless fragment parser facade. Construction is free and carries no global side effects.
#[derive(Debug, Default, Clone, Copy)]
pub struct HtmlFastPathParser;

fn is_simple_token(token: &Token, stack: &mut Vec<String>) -> bool {
    match token {
        Token::Characters(_) | Token::Comment(_) => true,
        Token::Tag(tag) if !tag.is_end_tag => {
            if SIMPLE_VOIDS.contains(&tag.name.as_str()) {
                return !tag.attrs.iter().any(|attr| attr.name.contains('\0'));
            }
            if !SIMPLE_CONTAINERS.contains(&tag.name.as_str()) || tag.self_closing {
                return false;
            }
            stack.push(tag.name.clone());
            true
        }
        Token::Tag(tag) => {
            if stack.last() != Some(&tag.name) {
                return false;
            }
            stack.pop();
            true
        }
        Token::Doctype(_) | Token::NullChar | Token::ProcessingInstruction { .. } => false,
        Token::Eof => stack.is_empty(),
    }
}

fn scan(input: &str) -> Option<Vec<Token>> {
    let mut tokenizer = Tokenizer::new(input);
    let mut stack = Vec::new();
    let mut tokens = Vec::new();
    loop {
        let token = tokenizer.next_token();
        let eof = matches!(token, Token::Eof);
        if !is_simple_token(&token, &mut stack) {
            return None;
        }
        tokens.push(token);
        if eof {
            return Some(tokens);
        }
    }
}

fn convert_attrs(document: &mut HtmlDocument, attrs: &[RawAttribute]) -> Option<Vec<Attribute>> {
    let mut out = Vec::with_capacity(attrs.len());
    for raw in attrs {
        let local_name = document.intern(&raw.name)?;
        out.push(Attribute {
            namespace: AttrNamespace::None,
            prefix: None,
            local_name,
            value: raw.value.clone(),
        });
    }
    Some(out)
}

fn insert_text_coalescing(document: &mut HtmlDocument, parent: NodeSlot, text: &str) {
    document.insert_text(parent, None, text);
}

fn build_fast(tokens: &[Token]) -> Option<HtmlDocument> {
    let mut document = HtmlDocument::new_fragment();
    let root = document.root();
    let mut stack = vec![root];
    for token in tokens {
        match token {
            Token::Characters(text) => {
                let parent = *stack.last()?;
                insert_text_coalescing(&mut document, parent, text);
            }
            Token::Comment(text) => {
                let parent = *stack.last()?;
                let node = document.create_comment(text.clone())?;
                document.append_child(parent, node);
            }
            Token::Tag(TagToken {
                is_end_tag: false,
                name,
                attrs,
                ..
            }) => {
                let parent = *stack.last()?;
                let attrs = convert_attrs(&mut document, attrs)?;
                let node = document.create_element(Namespace::Html, name, attrs)?;
                document.append_child(parent, node);
                if SIMPLE_CONTAINERS.contains(&name.as_str()) {
                    stack.push(node);
                }
            }
            Token::Tag(_) => {
                stack.pop();
            }
            Token::Eof => break,
            Token::Doctype(_) | Token::NullChar | Token::ProcessingInstruction { .. } => {
                return None;
            }
        }
    }
    (stack.len() == 1).then_some(document)
}

impl HtmlFastPathParser {
    /// Parses a fragment using the fast subset or the complete tree builder.
    ///
    /// The eligibility scan is total and occurs before allocation of any result node. Therefore
    /// fallback is genuinely zero-side-effect with respect to the output document and global state.
    ///
    /// # Errors
    /// Returns [`HtmlParserFailure`] only if the fallback parser exhausts node/atom capacity.
    pub fn parse_fragment(input: &str) -> Result<FastPathParseResult, HtmlParserFailure> {
        if let Some(tokens) = scan(input)
            && let Some(document) = build_fast(&tokens)
        {
            return Ok(FastPathParseResult {
                result: HtmlParseResult {
                    document,
                    errors: Vec::new(),
                    tokenizer_errors: Vec::new(),
                },
                used_fast_path: true,
            });
        }
        let result = parse_fragment(Namespace::Html, "div", input)?;
        Ok(FastPathParseResult {
            result,
            used_fast_path: false,
        })
    }
}
