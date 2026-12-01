// Renders the accessibility tree JSON produced by `ae-a11y` `panel_json`.

const MAX_JSON_DEPTH = 64;
const MAX_NODE_DEPTH = 1024;

type RoleName = "button" | "link" | "heading" | "textbox" | "image";

type A11yNode = {
  readonly id: number;
  readonly role: RoleName;
  readonly name: string;
  readonly level: number;
  readonly children: readonly A11yNode[];
};

type JsonNull = { readonly kind: "null" };
type JsonBool = { readonly kind: "bool"; readonly value: boolean };
type JsonNumber = { readonly kind: "number"; readonly text: string };
type JsonString = { readonly kind: "string"; readonly value: string };
type JsonArray = { readonly kind: "array"; readonly items: readonly JsonValue[] };
type JsonField = { readonly key: string; readonly value: JsonValue };
type JsonObject = { readonly kind: "object"; readonly fields: readonly JsonField[] };
type JsonValue = JsonNull | JsonBool | JsonNumber | JsonString | JsonArray | JsonObject;

type Read<T> =
  | { readonly ok: true; readonly value: T }
  | { readonly ok: false; readonly message: string };

type Cursor = {
  source: string;
  index: number;
  failure: string;
};

function reject<T>(message: string): Read<T> {
  return { ok: false, message };
}

function failed<T>(cursor: Cursor, message: string): Read<T> {
  if (cursor.failure.length === 0) cursor.failure = message;
  return { ok: false, message: cursor.failure };
}

function peek(cursor: Cursor): string {
  if (cursor.index >= cursor.source.length) return "";
  return cursor.source.charAt(cursor.index);
}

function bump(cursor: Cursor): string {
  const character = peek(cursor);
  if (character === "") return "";
  cursor.index += character.length;
  return character;
}

function skipWhitespace(cursor: Cursor): void {
  let character = peek(cursor);
  while (
    character === " " ||
    character === "\n" ||
    character === "\r" ||
    character === "\t"
  ) {
    bump(cursor);
    character = peek(cursor);
  }
}

function eat(cursor: Cursor, expected: string): Read<string> {
  if (!cursor.source.startsWith(expected, cursor.index)) {
    return failed(cursor, "unexpected token");
  }
  cursor.index += expected.length;
  return { ok: true, value: expected };
}

function isDigit(character: string): boolean {
  return character >= "0" && character <= "9";
}

function hexValue(character: string): number | null {
  if (character >= "0" && character <= "9") return character.charCodeAt(0) - 48;
  if (character >= "a" && character <= "f") return character.charCodeAt(0) - 87;
  if (character >= "A" && character <= "F") return character.charCodeAt(0) - 55;
  return null;
}

function readHex4(cursor: Cursor): Read<number> {
  let value = 0;
  for (let count = 0; count < 4; count += 1) {
    const digit = hexValue(bump(cursor));
    if (digit === null) return failed(cursor, "bad hex");
    value = value * 16 + digit;
  }
  return { ok: true, value };
}

function parseEscape(cursor: Cursor): Read<string> {
  const character = bump(cursor);
  if (character === '"') return { ok: true, value: '"' };
  if (character === "\\") return { ok: true, value: "\\" };
  if (character === "/") return { ok: true, value: "/" };
  if (character === "b") return { ok: true, value: "\u0008" };
  if (character === "f") return { ok: true, value: "\u000c" };
  if (character === "n") return { ok: true, value: "\n" };
  if (character === "r") return { ok: true, value: "\r" };
  if (character === "t") return { ok: true, value: "\t" };
  if (character !== "u") return failed(cursor, "bad string escape");
  const unit = readHex4(cursor);
  if (!unit.ok) return unit;
  if (unit.value >= 0xd800 && unit.value <= 0xdfff) {
    return failed(cursor, "lone surrogate");
  }
  return { ok: true, value: String.fromCharCode(unit.value) };
}

function parseString(cursor: Cursor): Read<string> {
  const opened = eat(cursor, '"');
  if (!opened.ok) return opened;
  let out = "";
  let character = bump(cursor);
  while (character !== "" && character !== '"') {
    if (character === "\\") {
      const escaped = parseEscape(cursor);
      if (!escaped.ok) return escaped;
      out += escaped.value;
    } else if (character.charCodeAt(0) < 0x20) {
      return failed(cursor, "raw control in string");
    } else {
      out += character;
    }
    character = bump(cursor);
  }
  if (character === '"') return { ok: true, value: out };
  return failed(cursor, "unterminated string");
}

function parseNumber(cursor: Cursor): Read<JsonValue> {
  const start = cursor.index;
  if (peek(cursor) === "-") bump(cursor);
  const head = peek(cursor);
  if (head === "0") {
    bump(cursor);
  } else if (head >= "1" && head <= "9") {
    while (isDigit(peek(cursor))) bump(cursor);
  } else {
    return failed(cursor, "bad number");
  }
  if (peek(cursor) === ".") {
    bump(cursor);
    if (!isDigit(peek(cursor))) return failed(cursor, "bad number");
    while (isDigit(peek(cursor))) bump(cursor);
  }
  const exponent = peek(cursor);
  if (exponent === "e" || exponent === "E") {
    bump(cursor);
    const sign = peek(cursor);
    if (sign === "+" || sign === "-") bump(cursor);
    if (!isDigit(peek(cursor))) return failed(cursor, "bad number");
    while (isDigit(peek(cursor))) bump(cursor);
  }
  return {
    ok: true,
    value: { kind: "number", text: cursor.source.slice(start, cursor.index) },
  };
}

function parseArray(cursor: Cursor, depth: number): Read<JsonValue> {
  const opened = eat(cursor, "[");
  if (!opened.ok) return opened;
  const items: JsonValue[] = [];
  skipWhitespace(cursor);
  if (peek(cursor) === "]") {
    bump(cursor);
    return { ok: true, value: { kind: "array", items } };
  }
  let closed = false;
  while (!closed) {
    const before = cursor.index;
    const item = parseValue(cursor, depth + 1);
    if (!item.ok) return item;
    items.push(item.value);
    skipWhitespace(cursor);
    if (peek(cursor) === ",") {
      bump(cursor);
      skipWhitespace(cursor);
    } else if (peek(cursor) === "]") {
      bump(cursor);
      closed = true;
    } else {
      return failed(cursor, "expected ',' or ']'");
    }
    if (!closed && cursor.index === before) return failed(cursor, "unterminated array");
  }
  return { ok: true, value: { kind: "array", items } };
}

function parseObject(cursor: Cursor, depth: number): Read<JsonValue> {
  const opened = eat(cursor, "{");
  if (!opened.ok) return opened;
  const fields: JsonField[] = [];
  skipWhitespace(cursor);
  if (peek(cursor) === "}") {
    bump(cursor);
    return { ok: true, value: { kind: "object", fields } };
  }
  let closed = false;
  while (!closed) {
    const before = cursor.index;
    skipWhitespace(cursor);
    if (peek(cursor) !== '"') return failed(cursor, "expected an object key");
    const key = parseString(cursor);
    if (!key.ok) return key;
    skipWhitespace(cursor);
    const colon = eat(cursor, ":");
    if (!colon.ok) return colon;
    const value = parseValue(cursor, depth + 1);
    if (!value.ok) return value;
    fields.push({ key: key.value, value: value.value });
    skipWhitespace(cursor);
    if (peek(cursor) === ",") {
      bump(cursor);
    } else if (peek(cursor) === "}") {
      bump(cursor);
      closed = true;
    } else {
      return failed(cursor, "expected ',' or '}'");
    }
    if (!closed && cursor.index === before) return failed(cursor, "unterminated object");
  }
  return { ok: true, value: { kind: "object", fields } };
}

function parseValue(cursor: Cursor, depth: number): Read<JsonValue> {
  if (cursor.failure.length > 0) return failed(cursor, cursor.failure);
  if (depth > MAX_JSON_DEPTH) return failed(cursor, "json nesting limit");
  skipWhitespace(cursor);
  const character = peek(cursor);
  if (character === "n") {
    const token = eat(cursor, "null");
    if (!token.ok) return token;
    return { ok: true, value: { kind: "null" } };
  }
  if (character === "t") {
    const token = eat(cursor, "true");
    if (!token.ok) return token;
    return { ok: true, value: { kind: "bool", value: true } };
  }
  if (character === "f") {
    const token = eat(cursor, "false");
    if (!token.ok) return token;
    return { ok: true, value: { kind: "bool", value: false } };
  }
  if (character === '"') {
    const text = parseString(cursor);
    if (!text.ok) return text;
    return { ok: true, value: { kind: "string", value: text.value } };
  }
  if (character === "[") return parseArray(cursor, depth);
  if (character === "{") return parseObject(cursor, depth);
  if (character === "-" || isDigit(character)) return parseNumber(cursor);
  return failed(cursor, "expected a json value");
}

function parseJson(snapshot: string): Read<JsonValue> {
  const cursor: Cursor = { source: snapshot, index: 0, failure: "" };
  skipWhitespace(cursor);
  const value = parseValue(cursor, 0);
  if (!value.ok) return value;
  skipWhitespace(cursor);
  if (cursor.index < cursor.source.length) return failed(cursor, "trailing input");
  return value;
}

function unsignedInteger(text: string): number | null {
  if (text === "0") return 0;
  if (text.length === 0 || text.charAt(0) === "0" || text.charAt(0) === "-") return null;
  let value = 0;
  for (let index = 0; index < text.length; index += 1) {
    const character = text.charAt(index);
    if (!isDigit(character)) return null;
    value = value * 10 + (character.charCodeAt(0) - 48);
    if (value > 0xffffffff) return null;
  }
  return value;
}

function requireField(record: JsonObject, key: string): Read<JsonValue> {
  let found: JsonValue | null = null;
  for (const entry of record.fields) {
    if (entry.key === key) found = entry.value;
  }
  if (found === null) return reject(`missing ${key}`);
  return { ok: true, value: found };
}

function readRole(value: JsonValue): Read<RoleName> {
  if (value.kind !== "string") return reject("role must be a string");
  if (value.value === "button") return { ok: true, value: "button" };
  if (value.value === "link") return { ok: true, value: "link" };
  if (value.value === "heading") return { ok: true, value: "heading" };
  if (value.value === "textbox") return { ok: true, value: "textbox" };
  if (value.value === "image") return { ok: true, value: "image" };
  return reject("role is not mapped");
}

function readUnsigned(value: JsonValue, label: string): Read<number> {
  if (value.kind !== "number") return reject(`${label} must be an integer`);
  const parsed = unsignedInteger(value.text);
  if (parsed === null) return reject(`${label} must be an integer`);
  return { ok: true, value: parsed };
}

function readNode(value: JsonValue, depth: number): Read<A11yNode> {
  if (depth > MAX_NODE_DEPTH) return reject("accessibility tree too deep");
  if (value.kind !== "object") return reject("accessibility node must be an object");
  const idField = requireField(value, "id");
  if (!idField.ok) return reject(idField.message);
  const id = readUnsigned(idField.value, "id");
  if (!id.ok) return reject(id.message);
  const roleField = requireField(value, "role");
  if (!roleField.ok) return reject(roleField.message);
  const role = readRole(roleField.value);
  if (!role.ok) return reject(role.message);
  const nameField = requireField(value, "name");
  if (!nameField.ok) return reject(nameField.message);
  if (nameField.value.kind !== "string") return reject("name must be a string");
  const levelField = requireField(value, "level");
  if (!levelField.ok) return reject(levelField.message);
  const level = readUnsigned(levelField.value, "level");
  if (!level.ok) return reject(level.message);
  const childrenField = requireField(value, "children");
  if (!childrenField.ok) return reject(childrenField.message);
  if (childrenField.value.kind !== "array") return reject("children must be an array");
  const children: A11yNode[] = [];
  for (const child of childrenField.value.items) {
    const read = readNode(child, depth + 1);
    if (!read.ok) return reject(read.message);
    children.push(read.value);
  }
  return {
    ok: true,
    value: {
      id: id.value,
      role: role.value,
      name: nameField.value.value,
      level: level.value,
      children,
    },
  };
}

function readTree(value: JsonValue): Read<readonly A11yNode[]> {
  if (value.kind !== "object") return reject("snapshot must be an object");
  const treeField = requireField(value, "tree");
  if (!treeField.ok) return reject(treeField.message);
  if (treeField.value.kind !== "array") return reject("tree must be an array");
  const nodes: A11yNode[] = [];
  for (const item of treeField.value.items) {
    const node = readNode(item, 1);
    if (!node.ok) return reject(node.message);
    nodes.push(node.value);
  }
  return { ok: true, value: nodes };
}

function escapeHtml(text: string): string {
  let out = "";
  for (const character of text) {
    if (character === "&") out += "&amp;";
    else if (character === "<") out += "&lt;";
    else if (character === ">") out += "&gt;";
    else if (character === '"') out += "&quot;";
    else out += character;
  }
  return out;
}

function renderNode(node: A11yNode): string {
  let html = `<li data-id="${node.id}" data-role="${node.role}"`;
  if (node.role === "heading") html += ` data-level="${node.level}"`;
  html += ">";
  html += `<span class="a11y-role">${node.role}</span>`;
  if (node.role === "heading") html += `<span class="a11y-level">${node.level}</span>`;
  html += `<span class="a11y-name">${escapeHtml(node.name)}</span>`;
  if (node.children.length > 0) {
    html += `<ul class="a11y-tree">${renderNodes(node.children)}</ul>`;
  }
  html += "</li>";
  return html;
}

function renderNodes(nodes: readonly A11yNode[]): string {
  let html = "";
  for (const node of nodes) html += renderNode(node);
  return html;
}

function errorPanel(message: string): string {
  return `<p class="a11y-error">${escapeHtml(message)}</p>`;
}

/** Render `snapshot` as an accessibility tree, or an error paragraph. */
export function renderAccessibilityPanel(snapshot: string): string {
  const parsed = parseJson(snapshot);
  if (!parsed.ok) return errorPanel(parsed.message);
  const tree = readTree(parsed.value);
  if (!tree.ok) return errorPanel(tree.message);
  return `<ul class="a11y-tree">${renderNodes(tree.value)}</ul>`;
}
