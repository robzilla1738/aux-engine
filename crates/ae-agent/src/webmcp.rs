//! Native W3C `WebMCP` structured tool discovery, schema validation, and
//! deterministic dispatch (`SPEC.md §22.7`).
//!
//! Discovers page-declared tools directly from an [`ae_a11y::Snapshot`] without
//! JavaScript injection:
//! 1. JSON tool manifests in `<script type="application/webmcp+json">` blocks.
//! 2. Declarative HTML forms/elements carrying `data-webmcp-tool="<name>"`.

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{Snapshot, SnapshotNode};

use crate::provenance::{StyleProbe, TrustTier, attr_value, index_children, index_nodes};

/// JSON-compatible value passed to or returned from a `WebMCP` tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpValue {
    /// JSON `null`.
    Null,
    /// JSON boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// UTF-8 string.
    Text(String),
    /// Ordered JSON array.
    Array(Vec<McpValue>),
    /// Lexicographically ordered JSON object.
    Object(BTreeMap<String, McpValue>),
}

/// Typed JSON Schema parameter domain for one `WebMCP` tool argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebMcpParamType {
    /// Arbitrary string (`"type": "string"`).
    String,
    /// Integer (`"type": "integer"` or `"number"`).
    Integer,
    /// Boolean (`"type": "boolean"`).
    Boolean,
    /// String restricted to an explicit `"enum"` list.
    Enum(Vec<String>),
}

/// Schema for a single named parameter on a [`WebMcpTool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpParam {
    /// Parameter key.
    pub name: String,
    /// Expected parameter type / enum domain.
    pub param_type: WebMcpParamType,
    /// Whether callers must supply this parameter.
    pub required: bool,
    /// Human/agent description of the parameter.
    pub description: String,
}

/// One discovered W3C `WebMCP` page-declared structured tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpTool {
    /// Unique tool identifier within the document.
    pub name: String,
    /// Description declared by the page.
    pub description: String,
    /// Snapshot node ID where the tool was declared.
    pub source_node_id: u32,
    /// Trust tier of the declaring node's frame/origin.
    pub trust_tier: TrustTier,
    /// Ordered parameter schemas.
    pub parameters: Vec<WebMcpParam>,
}

/// Validation or dispatch failure for a `WebMCP` tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebMcpError {
    /// No tool with `name` is registered on the page.
    UnknownTool {
        /// Requested tool name.
        name: String,
    },
    /// Two declarations on the page attempted to register the same tool name.
    DuplicateTool {
        /// Conflicting tool name.
        name: String,
    },
    /// Malformed `<script type="application/webmcp+json">` manifest.
    MalformedManifest {
        /// Declaring `<script>` node ID.
        node_id: u32,
        /// Parse/schema error detail.
        reason: String,
    },
    /// Required parameter was omitted or `null`.
    MissingRequiredParam {
        /// Tool name.
        tool: String,
        /// Missing parameter name.
        param: String,
    },
    /// Caller supplied a parameter not declared in the tool's schema.
    UnexpectedParam {
        /// Tool name.
        tool: String,
        /// Undeclared parameter name.
        param: String,
    },
    /// Parameter value violated its declared [`WebMcpParamType`].
    InvalidParamType {
        /// Tool name.
        tool: String,
        /// Parameter name.
        param: String,
    },
    /// Tool handler returned an application-level rejection.
    ExecutionFailed {
        /// Failure message.
        reason: String,
    },
}

impl fmt::Display for WebMcpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTool { name } => write!(formatter, "unknown WebMCP tool '{name}'"),
            Self::DuplicateTool { name } => write!(formatter, "duplicate WebMCP tool '{name}'"),
            Self::MalformedManifest { node_id, reason } => {
                write!(
                    formatter,
                    "malformed WebMCP manifest at node {node_id}: {reason}"
                )
            }
            Self::MissingRequiredParam { tool, param } => {
                write!(
                    formatter,
                    "WebMCP tool '{tool}' requires parameter '{param}'"
                )
            }
            Self::UnexpectedParam { tool, param } => {
                write!(
                    formatter,
                    "WebMCP tool '{tool}' rejects undeclared parameter '{param}'"
                )
            }
            Self::InvalidParamType { tool, param } => {
                write!(
                    formatter,
                    "WebMCP tool '{tool}' parameter '{param}' has wrong type"
                )
            }
            Self::ExecutionFailed { reason } => {
                write!(formatter, "WebMCP execution failed: {reason}")
            }
        }
    }
}

impl std::error::Error for WebMcpError {}

/// Registry of `WebMCP` tools discovered from a page snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebMcpRegistry {
    tools: BTreeMap<String, WebMcpTool>,
}

impl WebMcpRegistry {
    /// Discovers all `WebMCP` tools declared in `snapshot`, tagging each with its
    /// [`TrustTier`] from `probes` (defaulting to [`TrustTier::FirstParty`]).
    ///
    /// # Errors
    /// Returns [`WebMcpError::MalformedManifest`] on invalid JSON manifests or
    /// [`WebMcpError::DuplicateTool`] when two declarations collide.
    pub fn discover(
        snapshot: &Snapshot,
        probes: &BTreeMap<u32, StyleProbe>,
    ) -> Result<Self, WebMcpError> {
        let by_id = index_nodes(snapshot);
        let children = index_children(snapshot);
        let mut tools = BTreeMap::new();
        for node in snapshot.nodes() {
            let tier = probes
                .get(&node.id)
                .map_or(TrustTier::FirstParty, |p| p.trust_tier);
            if is_webmcp_script(node) {
                let text = script_text(node.id, &by_id, &children);
                for tool in parse_manifest_tools(node.id, tier, &text)? {
                    insert_unique(&mut tools, tool)?;
                }
            } else if let Some(raw_name) = attr_value(node, "data-webmcp-tool") {
                let name = raw_name.trim();
                if !name.is_empty() {
                    let tool = parse_declarative_tool(node, tier, &by_id, &children);
                    insert_unique(&mut tools, tool)?;
                }
            }
        }
        Ok(Self { tools })
    }

    /// Ordered slice-like iterator over discovered tools.
    pub fn tools(&self) -> impl Iterator<Item = &WebMcpTool> {
        self.tools.values()
    }

    /// Looks up a discovered tool by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&WebMcpTool> {
        self.tools.get(name)
    }

    /// Number of discovered tools.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tools were discovered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Validates `args` against the schema of `tool_name` and invokes `handler`.
    ///
    /// # Errors
    /// Returns [`WebMcpError`] if the tool is missing, any parameter fails
    /// schema validation, or `handler` rejects the call.
    pub fn invoke<F>(
        &self,
        tool_name: &str,
        args: &BTreeMap<String, McpValue>,
        handler: F,
    ) -> Result<McpValue, WebMcpError>
    where
        F: FnOnce(&WebMcpTool, &BTreeMap<String, McpValue>) -> Result<McpValue, String>,
    {
        let tool = self
            .tools
            .get(tool_name)
            .ok_or_else(|| WebMcpError::UnknownTool {
                name: tool_name.to_owned(),
            })?;
        validate_webmcp_call(tool, args)?;
        handler(tool, args).map_err(|reason| WebMcpError::ExecutionFailed { reason })
    }
}

/// Validates `args` against `tool`'s declared parameter schema.
///
/// # Errors
/// Rejects missing required parameters, unknown parameter names, and type or
/// enum mismatches.
pub fn validate_webmcp_call(
    tool: &WebMcpTool,
    args: &BTreeMap<String, McpValue>,
) -> Result<(), WebMcpError> {
    for key in args.keys() {
        if !tool.parameters.iter().any(|p| p.name == *key) {
            return Err(WebMcpError::UnexpectedParam {
                tool: tool.name.clone(),
                param: key.clone(),
            });
        }
    }
    for param in &tool.parameters {
        match args.get(&param.name) {
            None | Some(McpValue::Null) => {
                if param.required {
                    return Err(WebMcpError::MissingRequiredParam {
                        tool: tool.name.clone(),
                        param: param.name.clone(),
                    });
                }
            }
            Some(val) => {
                let ok = match (&param.param_type, val) {
                    (WebMcpParamType::String, McpValue::Text(_))
                    | (WebMcpParamType::Integer, McpValue::Int(_))
                    | (WebMcpParamType::Boolean, McpValue::Bool(_)) => true,
                    (WebMcpParamType::Enum(variants), McpValue::Text(s)) => variants.contains(s),
                    _ => false,
                };
                if !ok {
                    return Err(WebMcpError::InvalidParamType {
                        tool: tool.name.clone(),
                        param: param.name.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}

fn insert_unique(
    tools: &mut BTreeMap<String, WebMcpTool>,
    tool: WebMcpTool,
) -> Result<(), WebMcpError> {
    if tools.contains_key(&tool.name) {
        return Err(WebMcpError::DuplicateTool { name: tool.name });
    }
    tools.insert(tool.name.clone(), tool);
    Ok(())
}

fn is_webmcp_script(node: &SnapshotNode) -> bool {
    node.local_name.eq_ignore_ascii_case("script")
        && attr_value(node, "type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/webmcp+json"))
}

fn script_text(
    id: u32,
    by_id: &BTreeMap<u32, &SnapshotNode>,
    children: &BTreeMap<u32, Vec<u32>>,
) -> String {
    let mut out = String::new();
    if let Some(kids) = children.get(&id) {
        for &kid_id in kids {
            if let Some(kid) = by_id.get(&kid_id)
                && kid.local_name.eq_ignore_ascii_case("#text")
            {
                out.push_str(&kid.text);
            }
        }
    }
    out
}

fn parse_declarative_tool(
    root: &SnapshotNode,
    trust_tier: TrustTier,
    by_id: &BTreeMap<u32, &SnapshotNode>,
    children: &BTreeMap<u32, Vec<u32>>,
) -> WebMcpTool {
    let name = attr_value(root, "data-webmcp-tool")
        .unwrap_or("")
        .trim()
        .to_owned();
    let description = attr_value(root, "data-webmcp-description")
        .or_else(|| attr_value(root, "aria-label"))
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut parameters = Vec::new();
    let mut stack: Vec<u32> = children
        .get(&root.id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect();
    while let Some(id) = stack.pop() {
        let Some(node) = by_id.get(&id).copied() else {
            continue;
        };
        if matches!(
            node.local_name.to_ascii_lowercase().as_str(),
            "input" | "select" | "textarea"
        ) && let Some(param) = declarative_control_param(node, by_id, children)
        {
            parameters.push(param);
        }
        if let Some(kids) = children.get(&id) {
            for &kid in kids.iter().rev() {
                stack.push(kid);
            }
        }
    }
    WebMcpTool {
        name,
        description,
        source_node_id: root.id,
        trust_tier,
        parameters,
    }
}

fn declarative_control_param(
    node: &SnapshotNode,
    by_id: &BTreeMap<u32, &SnapshotNode>,
    children: &BTreeMap<u32, Vec<u32>>,
) -> Option<WebMcpParam> {
    let name = attr_value(node, "data-webmcp-param")
        .or_else(|| attr_value(node, "name"))?
        .trim();
    if name.is_empty() {
        return None;
    }
    let required = node
        .attributes
        .iter()
        .any(|a| a.name.eq_ignore_ascii_case("required"));
    let description = attr_value(node, "aria-label")
        .or_else(|| attr_value(node, "placeholder"))
        .unwrap_or("")
        .to_owned();
    let param_type = if node.local_name.eq_ignore_ascii_case("select") {
        let mut variants = Vec::new();
        if let Some(kids) = children.get(&node.id) {
            for &kid_id in kids {
                if let Some(opt) = by_id.get(&kid_id).copied()
                    && opt.local_name.eq_ignore_ascii_case("option")
                    && let Some(val) = attr_value(opt, "value")
                {
                    variants.push(val.to_owned());
                }
            }
        }
        if variants.is_empty() {
            WebMcpParamType::String
        } else {
            WebMcpParamType::Enum(variants)
        }
    } else {
        match attr_value(node, "type")
            .unwrap_or("text")
            .to_ascii_lowercase()
            .as_str()
        {
            "number" | "range" => WebMcpParamType::Integer,
            "checkbox" => WebMcpParamType::Boolean,
            _ => WebMcpParamType::String,
        }
    };
    Some(WebMcpParam {
        name: name.to_owned(),
        param_type,
        required,
        description,
    })
}

fn parse_manifest_tools(
    node_id: u32,
    trust_tier: TrustTier,
    raw_json: &str,
) -> Result<Vec<WebMcpTool>, WebMcpError> {
    let parsed = JsonParser::parse(raw_json)
        .map_err(|reason| WebMcpError::MalformedManifest { node_id, reason })?;
    let McpValue::Object(root) = parsed else {
        return Err(WebMcpError::MalformedManifest {
            node_id,
            reason: "manifest root must be a JSON object".to_owned(),
        });
    };
    if let Some(tools_val) = root.get("tools") {
        let McpValue::Array(items) = tools_val else {
            return Err(WebMcpError::MalformedManifest {
                node_id,
                reason: "'tools' must be an array".to_owned(),
            });
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(tool_from_json_value(node_id, trust_tier, item)?);
        }
        Ok(out)
    } else {
        Ok(vec![tool_from_json_object(node_id, trust_tier, &root)?])
    }
}

fn tool_from_json_value(
    node_id: u32,
    trust_tier: TrustTier,
    val: &McpValue,
) -> Result<WebMcpTool, WebMcpError> {
    let McpValue::Object(obj) = val else {
        return Err(WebMcpError::MalformedManifest {
            node_id,
            reason: "tool entry must be an object".to_owned(),
        });
    };
    tool_from_json_object(node_id, trust_tier, obj)
}

fn tool_from_json_object(
    node_id: u32,
    trust_tier: TrustTier,
    obj: &BTreeMap<String, McpValue>,
) -> Result<WebMcpTool, WebMcpError> {
    let Some(McpValue::Text(name)) = obj.get("name") else {
        return Err(WebMcpError::MalformedManifest {
            node_id,
            reason: "tool object missing string 'name'".to_owned(),
        });
    };
    if name.trim().is_empty() {
        return Err(WebMcpError::MalformedManifest {
            node_id,
            reason: "tool 'name' must not be empty".to_owned(),
        });
    }
    let description = match obj.get("description") {
        Some(McpValue::Text(s)) => s.clone(),
        _ => String::new(),
    };
    let parameters = match obj.get("inputSchema") {
        Some(McpValue::Object(schema)) => parse_json_schema_properties(node_id, schema)?,
        None => Vec::new(),
        _ => {
            return Err(WebMcpError::MalformedManifest {
                node_id,
                reason: "'inputSchema' must be an object".to_owned(),
            });
        }
    };
    Ok(WebMcpTool {
        name: name.clone(),
        description,
        source_node_id: node_id,
        trust_tier,
        parameters,
    })
}

fn parse_json_schema_properties(
    node_id: u32,
    schema: &BTreeMap<String, McpValue>,
) -> Result<Vec<WebMcpParam>, WebMcpError> {
    let mut required_names = Vec::new();
    if let Some(McpValue::Array(req_list)) = schema.get("required") {
        for item in req_list {
            if let McpValue::Text(s) = item {
                required_names.push(s.clone());
            }
        }
    }
    let Some(McpValue::Object(props)) = schema.get("properties") else {
        return Ok(Vec::new());
    };
    let mut params = Vec::with_capacity(props.len());
    for (prop_name, prop_val) in props {
        let McpValue::Object(prop_obj) = prop_val else {
            return Err(WebMcpError::MalformedManifest {
                node_id,
                reason: format!("property '{prop_name}' schema must be an object"),
            });
        };
        let description = match prop_obj.get("description") {
            Some(McpValue::Text(d)) => d.clone(),
            _ => String::new(),
        };
        let param_type = parse_param_type(node_id, prop_name, prop_obj)?;
        params.push(WebMcpParam {
            name: prop_name.clone(),
            param_type,
            required: required_names.contains(prop_name),
            description,
        });
    }
    Ok(params)
}

fn parse_param_type(
    node_id: u32,
    prop_name: &str,
    prop_obj: &BTreeMap<String, McpValue>,
) -> Result<WebMcpParamType, WebMcpError> {
    if let Some(McpValue::Array(enum_items)) = prop_obj.get("enum") {
        let mut variants = Vec::with_capacity(enum_items.len());
        for v in enum_items {
            let McpValue::Text(s) = v else {
                return Err(WebMcpError::MalformedManifest {
                    node_id,
                    reason: format!("enum for '{prop_name}' must contain strings"),
                });
            };
            variants.push(s.clone());
        }
        return Ok(WebMcpParamType::Enum(variants));
    }
    match prop_obj.get("type") {
        Some(McpValue::Text(t)) => match t.as_str() {
            "string" => Ok(WebMcpParamType::String),
            "integer" | "number" => Ok(WebMcpParamType::Integer),
            "boolean" => Ok(WebMcpParamType::Boolean),
            other => Err(WebMcpError::MalformedManifest {
                node_id,
                reason: format!("unsupported JSON Schema type '{other}' on '{prop_name}'"),
            }),
        },
        _ => Err(WebMcpError::MalformedManifest {
            node_id,
            reason: format!("property '{prop_name}' missing 'type'"),
        }),
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<McpValue, String> {
        let mut parser = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let val = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err("trailing characters after JSON value".to_owned());
        }
        Ok(val)
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<McpValue, String> {
        if depth > 32 {
            return Err("JSON nesting depth exceeded".to_owned());
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("unexpected end of JSON".to_owned());
        };
        match b {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(McpValue::Text),
            b't' => self.consume_literal(b"true", McpValue::Bool(true)),
            b'f' => self.consume_literal(b"false", McpValue::Bool(false)),
            b'n' => self.consume_literal(b"null", McpValue::Null),
            b'-' | b'0'..=b'9' => self.parse_int().map(McpValue::Int),
            _ => Err(format!("unexpected JSON byte 0x{b:02x}")),
        }
    }

    fn consume_literal(&mut self, lit: &[u8], val: McpValue) -> Result<McpValue, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid JSON literal".to_owned())
        }
    }

    fn parse_int(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_owned())?;
        text.parse::<i64>()
            .map_err(|_| "invalid integer literal".to_owned())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("unterminated escape".to_owned());
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        _ => return Err("unsupported JSON string escape".to_owned()),
                    }
                }
                _ => {
                    self.pos -= 1;
                    let tail = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                    let ch = tail
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected EOF in string".to_owned())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_array(&mut self, depth: usize) -> Result<McpValue, String> {
        self.pos += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(McpValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(McpValue::Array(items));
                }
                _ => return Err("expected ',' or ']' in JSON array".to_owned()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<McpValue, String> {
        self.pos += 1;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(McpValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err("expected string key in JSON object".to_owned());
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("expected ':' after key in JSON object".to_owned());
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(McpValue::Object(map));
                }
                _ => return Err("expected ',' or '}' in JSON object".to_owned()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::NodeBounds;
    use ae_a11y::Attribute;

    fn el(id: u32, parent: Option<u32>, tag: &str, attrs: &[(&str, &str)]) -> SnapshotNode {
        SnapshotNode {
            id,
            parent,
            local_name: tag.to_owned(),
            attributes: attrs
                .iter()
                .map(|(k, v)| Attribute {
                    name: (*k).to_owned(),
                    value: (*v).to_owned(),
                })
                .collect(),
            text: String::new(),
        }
    }

    fn txt(id: u32, parent: u32, value: &str) -> SnapshotNode {
        SnapshotNode {
            id,
            parent: Some(parent),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: value.to_owned(),
        }
    }

    #[test]
    fn webmcp_discovers_json_manifest_and_declarative_form_tools_and_enforces_schemas()
    -> Result<(), String> {
        let manifest = r#"{
          "tools": [
            {
              "name": "search_flights",
              "description": "Search flights by cabin and passenger count",
              "inputSchema": {
                "type": "object",
                "required": ["destination", "passengers"],
                "properties": {
                  "destination": { "type": "string", "description": "IATA code" },
                  "passengers": { "type": "integer" },
                  "cabin": { "type": "string", "enum": ["economy", "business"] }
                }
              }
            }
          ]
        }"#;
        let snapshot = Snapshot::new(vec![
            el(1, None, "body", &[]),
            el(2, Some(1), "script", &[("type", "application/webmcp+json")]),
            txt(3, 2, manifest),
            el(
                4,
                Some(1),
                "form",
                &[
                    ("data-webmcp-tool", "subscribe_alerts"),
                    ("data-webmcp-description", "Subscribe to fare alerts"),
                ],
            ),
            el(
                5,
                Some(4),
                "input",
                &[("name", "email"), ("type", "email"), ("required", "")],
            ),
            el(
                6,
                Some(4),
                "input",
                &[("name", "instant"), ("type", "checkbox")],
            ),
        ])
        .map_err(|e| e.to_string())?;

        let mut probes = BTreeMap::new();
        let mut iframe_probe = StyleProbe::visible_first_party(
            "https://widget.example",
            NodeBounds::new(0, 0, 100, 40),
        );
        iframe_probe.trust_tier = TrustTier::ThirdPartyIframe;
        probes.insert(4, iframe_probe);

        let registry = WebMcpRegistry::discover(&snapshot, &probes).map_err(|e| e.to_string())?;
        assert_eq!(registry.len(), 2);
        let flights = registry
            .get("search_flights")
            .ok_or("missing search_flights")?;
        assert_eq!(flights.trust_tier, TrustTier::FirstParty);
        let alerts = registry
            .get("subscribe_alerts")
            .ok_or("missing subscribe_alerts")?;
        assert_eq!(alerts.trust_tier, TrustTier::ThirdPartyIframe);

        let mut valid_args = BTreeMap::new();
        valid_args.insert("destination".to_owned(), McpValue::Text("HND".to_owned()));
        valid_args.insert("passengers".to_owned(), McpValue::Int(2));
        valid_args.insert("cabin".to_owned(), McpValue::Text("business".to_owned()));
        let res = registry
            .invoke("search_flights", &valid_args, |tool, args| {
                Ok(McpValue::Text(format!("{}:{}", tool.name, args.len())))
            })
            .map_err(|e| e.to_string())?;
        assert_eq!(res, McpValue::Text("search_flights:3".to_owned()));

        // Reject invalid enum value:
        let mut bad_enum = valid_args.clone();
        bad_enum.insert("cabin".to_owned(), McpValue::Text("first".to_owned()));
        assert_eq!(
            registry.invoke("search_flights", &bad_enum, |_, _| Ok(McpValue::Null)),
            Err(WebMcpError::InvalidParamType {
                tool: "search_flights".to_owned(),
                param: "cabin".to_owned(),
            })
        );

        // Reject undeclared extra field:
        let mut extra = valid_args;
        extra.insert("injected".to_owned(), McpValue::Bool(true));
        assert_eq!(
            registry.invoke("search_flights", &extra, |_, _| Ok(McpValue::Null)),
            Err(WebMcpError::UnexpectedParam {
                tool: "search_flights".to_owned(),
                param: "injected".to_owned(),
            })
        );
        Ok(())
    }
}
