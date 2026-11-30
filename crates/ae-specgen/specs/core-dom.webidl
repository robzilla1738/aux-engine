// Spec: WHATWG DOM Standard §2-§4 & WHATWG HTML Living Standard §3.2, §7.2
// Pinned core WebIDL snapshot with Aux Engine DOMJIT intrinsic metadata (SPEC §9, §14).

enum ShadowRootMode {
  "open",
  "closed"
};

enum SlotAssignmentMode {
  "manual",
  "named"
};

dictionary EventInit {
  boolean bubbles = false;
  boolean cancelable = false;
  boolean composed = false;
};

dictionary EventListenerOptions {
  boolean capture = false;
};

dictionary AddEventListenerOptions : EventListenerOptions {
  boolean passive;
  boolean once = false;
  AbortSignal signal;
};

dictionary ShadowRootInit {
  required ShadowRootMode mode;
  boolean delegatesFocus = false;
  SlotAssignmentMode slotAssignment = "named";
  boolean clonable = false;
  boolean serializable = false;
};

[Exposed=*]
interface EventTarget {
  constructor();

  undefined addEventListener(DOMString type, EventListener? callback, optional (AddEventListenerOptions or boolean) options = {});
  undefined removeEventListener(DOMString type, EventListener? callback, optional (EventListenerOptions or boolean) options = {});
  boolean dispatchEvent(Event event);
};

interface mixin ChildNode {
  [CEReactions] undefined remove();
};

interface mixin ParentNode {
  [SameObject] readonly attribute HTMLCollection children;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Element? firstElementChild;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Element? lastElementChild;
  [DOMJIT=(Getter, Pure)] readonly attribute unsigned long childElementCount;
};

[Exposed=Window]
interface Node : EventTarget {
  const unsigned short ELEMENT_NODE = 1;
  const unsigned short ATTRIBUTE_NODE = 2;
  const unsigned short TEXT_NODE = 3;
  const unsigned short CDATA_SECTION_NODE = 4;
  const unsigned short PROCESSING_INSTRUCTION_NODE = 7;
  const unsigned short COMMENT_NODE = 8;
  const unsigned short DOCUMENT_NODE = 9;
  const unsigned short DOCUMENT_TYPE_NODE = 10;
  const unsigned short DOCUMENT_FRAGMENT_NODE = 11;

  [DOMJIT=(Getter, Pure)] readonly attribute unsigned short nodeType;
  [DOMJIT=(Getter, Pure)] readonly attribute DOMString nodeName;
  [DOMJIT=(Getter, Pure)] readonly attribute boolean isConnected;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Document? ownerDocument;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? parentNode;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Element? parentElement;
  [SameObject] readonly attribute NodeList childNodes;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? firstChild;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? lastChild;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? previousSibling;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Node? nextSibling;

  [CEReactions] attribute DOMString? nodeValue;
  [CEReactions] attribute DOMString? textContent;

  [CEReactions] Node insertBefore(Node node, Node? child);
  [CEReactions] Node appendChild(Node node);
  [CEReactions] Node replaceChild(Node node, Node child);
  [CEReactions] Node removeChild(Node child);
  [CEReactions] Node cloneNode(optional boolean subtree = false);
  boolean contains(Node? other);
};

[Exposed=Window]
interface Element : Node {
  [DOMJIT=(Getter, Pure)] readonly attribute DOMString? namespaceURI;
  [DOMJIT=(Getter, Pure)] readonly attribute DOMString? prefix;
  [DOMJIT=(Getter, Pure)] readonly attribute DOMString localName;
  [DOMJIT=(Getter, Pure)] readonly attribute DOMString tagName;

  [CEReactions, DOMJIT=(Getter, SoaAttr)] attribute DOMString id;
  [CEReactions, DOMJIT=(Getter, SoaAttr)] attribute DOMString className;
  [SameObject] readonly attribute DOMTokenList classList;
  [CEReactions] attribute DOMString slot;

  boolean hasAttributes();
  [DOMJIT=(Pure, SoaAttr)] DOMString? getAttribute(DOMString qualifiedName);
  [CEReactions] undefined setAttribute(DOMString qualifiedName, DOMString value);
  [CEReactions] undefined removeAttribute(DOMString qualifiedName);
  [DOMJIT=(Pure, SoaAttr)] boolean hasAttribute(DOMString qualifiedName);
  ShadowRoot attachShadow(ShadowRootInit init);
};

Element includes ChildNode;
Element includes ParentNode;

[Exposed=Window]
interface Document : Node {
  constructor();

  [SameObject] readonly attribute DOMImplementation implementation;
  readonly attribute USVString URL;
  readonly attribute USVString documentURI;
  readonly attribute DOMString compatMode;
  readonly attribute DOMString characterSet;
  readonly attribute DOMString contentType;

  [LegacyUnforgeable] readonly attribute Location? location;
  [CEReactions] attribute DOMString title;
  [CEReactions] attribute HTMLElement? body;
  readonly attribute HTMLElement? head;
  [DOMJIT=(Getter, SoaSlot)] readonly attribute Element? documentElement;

  [CEReactions] Element createElement(DOMString localName);
  Text createTextNode(DOMString data);
  Comment createComment(DOMString data);
  DocumentFragment createDocumentFragment();
  [DOMJIT=(Pure, IdIndex)] Element? getElementById(DOMString elementId);
};

Document includes ParentNode;

[Global=Window, Exposed=Window]
interface Window : EventTarget {
  [LegacyUnforgeable] readonly attribute WindowProxy window;
  readonly attribute WindowProxy self;
  [LegacyUnforgeable] readonly attribute Document document;
  [LegacyUnforgeable] readonly attribute Location location;
  [SameObject] readonly attribute History history;
  [SameObject] readonly attribute Navigator navigator;
  [DOMJIT=(Getter, Pure)] readonly attribute double devicePixelRatio;

  undefined queueMicrotask(VoidFunction callback);
};

[Exposed=Window]
interface HTMLElement : Element {
  [CEReactions] attribute DOMString title;
  [CEReactions] attribute DOMString lang;
  [CEReactions] attribute DOMString dir;
  [CEReactions] attribute boolean hidden;
  [CEReactions] attribute long tabIndex;
  [SameObject] readonly attribute DOMStringMap dataset;

  undefined click();
  undefined focus();
  undefined blur();
};
