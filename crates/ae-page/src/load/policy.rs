//! A document's Content Security Policy, as its scripts meet it.
//!
//! The loaders ask [`DocumentPolicy`] about each fetch; the realm asks the
//! [`ScriptPolicy`] made here about each script and each string it compiles.

use std::rc::Rc;
use std::sync::Arc;

use ae_net::document_policy::DocumentPolicy;
use ae_runtime::{CodePolicy, ScriptPolicy};

#[derive(Debug)]
struct PagePolicy(Arc<DocumentPolicy>);

impl ScriptPolicy for PagePolicy {
    fn allows_external(&self, src: &str, nonce: Option<&str>, parser_inserted: bool) -> bool {
        self.0.allows_script_element(src, nonce, parser_inserted)
    }

    fn allows_inline(&self, nonce: Option<&str>, source: &str) -> bool {
        self.0.allows_inline_script(nonce, source)
    }

    fn code_policy(&self) -> CodePolicy {
        CodePolicy {
            eval: self.0.allows_eval(),
            handlers: self.0.allows_inline_handlers(),
        }
    }
}

/// The policy of the document at `url`, served with the
/// `Content-Security-Policy` header values `headers` joined with commas.
#[must_use]
pub fn document_policy(headers: &str, url: &str) -> Option<Arc<DocumentPolicy>> {
    let url = ae_url::Url::parse(url).ok()?;
    DocumentPolicy::parse(headers, &url).map(Arc::new)
}

/// The form of `policy` a realm enforces.
#[must_use]
pub fn script_policy(policy: Arc<DocumentPolicy>) -> Rc<dyn ScriptPolicy> {
    Rc::new(PagePolicy(policy))
}
