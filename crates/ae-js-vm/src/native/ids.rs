/// Reserved for a base class constructor. Nothing in this tier stores it.
#[allow(dead_code)]
pub(crate) const CLASS_CTOR: u32 = 1;
pub(crate) const N_NOP: u32 = 1;
pub(crate) const N_OBJECT: u32 = 2;
pub(crate) const N_FUNCTION: u32 = 3;
pub(crate) const N_ARRAY: u32 = 4;
pub(crate) const N_STRING: u32 = 5;
pub(crate) const N_NUMBER: u32 = 6;
pub(crate) const N_BOOLEAN: u32 = 7;
pub(crate) const N_ERROR: u32 = 8;
pub(crate) const N_TYPE_ERROR: u32 = 9;
pub(crate) const N_REF_ERROR: u32 = 10;
pub(crate) const N_SYNTAX_ERROR: u32 = 11;
pub(crate) const N_RANGE_ERROR: u32 = 12;
pub(crate) const N_EVAL_ERROR: u32 = 13;
pub(crate) const N_URI_ERROR: u32 = 14;
pub(crate) const N_REGEXP: u32 = 15;
pub(crate) const N_SYMBOL: u32 = 16;
pub(crate) const N_PARSE_INT: u32 = 17;
pub(crate) const N_PARSE_FLOAT: u32 = 18;
pub(crate) const N_IS_NAN: u32 = 19;
pub(crate) const N_IS_FINITE: u32 = 20;
pub(crate) const N_ESCAPE: u32 = 21;
pub(crate) const N_UNESCAPE: u32 = 22;
pub(crate) const N_ENCODE_URI: u32 = 23;
pub(crate) const N_DECODE_URI: u32 = 24;
pub(crate) const N_ENCODE_URI_COMPONENT: u32 = 25;
pub(crate) const N_DECODE_URI_COMPONENT: u32 = 26;
pub(crate) const N_EVAL: u32 = 27;
pub(crate) const N_OBJ_KEYS: u32 = 28;
pub(crate) const N_OBJ_ASSIGN: u32 = 29;
pub(crate) const N_OBJ_GET_PROTO: u32 = 30;
pub(crate) const N_OBJ_SET_PROTO: u32 = 31;
pub(crate) const N_OBJ_DEFINE: u32 = 32;
pub(crate) const N_OBJ_CREATE: u32 = 33;
pub(crate) const N_OBJ_PREVENT: u32 = 34;
pub(crate) const N_OBJ_IS_EXT: u32 = 35;
pub(crate) const N_OBJ_HAS_OWN: u32 = 36;
pub(crate) const N_OBJ_TO_STRING: u32 = 37;
pub(crate) const N_OBJ_VALUE_OF: u32 = 38;
pub(crate) const N_HAS_OWN_PROP: u32 = 39;
pub(crate) const N_FN_CALL: u32 = 40;
pub(crate) const N_FN_APPLY: u32 = 41;
pub(crate) const N_FN_BIND: u32 = 42;
pub(crate) const N_FN_TO_STRING: u32 = 43;
pub(crate) const N_ARR_PUSH: u32 = 44;
pub(crate) const N_ARR_POP: u32 = 45;
pub(crate) const N_ARR_SHIFT: u32 = 46;
pub(crate) const N_ARR_UNSHIFT: u32 = 47;
pub(crate) const N_ARR_JOIN: u32 = 48;
pub(crate) const N_ARR_MAP: u32 = 49;
pub(crate) const N_ARR_FILTER: u32 = 50;
pub(crate) const N_ARR_REDUCE: u32 = 51;
pub(crate) const N_ARR_FOREACH: u32 = 52;
pub(crate) const N_ARR_SLICE: u32 = 53;
pub(crate) const N_ARR_INDEX_OF: u32 = 54;
pub(crate) const N_ARR_INCLUDES: u32 = 55;
pub(crate) const N_ARR_CONCAT: u32 = 56;
pub(crate) const N_ARR_IS_ARRAY: u32 = 57;
pub(crate) const N_ARR_FROM: u32 = 382;
pub(crate) const N_ARR_OF: u32 = 832;
pub(crate) const N_MATH_SUM_PRECISE: u32 = 833;
pub(crate) const N_TA_ABSTRACT: u32 = 384;
pub(crate) const N_262_DETACH: u32 = 385;
pub(crate) const N_262_CREATE_REALM: u32 = 520;
pub(crate) const N_262_REALM_EVAL: u32 = 521;
pub(crate) const N_262_EVAL_SCRIPT: u32 = 545;

// ShadowRealm (test262 proposal): the constructor, its two prototype methods,
// and the wrapper/boundary helpers all run as natives.
pub(crate) const N_SHADOW_REALM: u32 = 875;
pub(crate) const N_SHADOW_REALM_EVALUATE: u32 = 876;
pub(crate) const N_SHADOW_REALM_IMPORT_VALUE: u32 = 877;
pub(crate) const N_WRAPPED_FUNCTION: u32 = 878;
pub(crate) const N_SHADOW_EXPORT_GETTER: u32 = 879;
pub(crate) const N_SHADOW_IMPORT_ERROR: u32 = 880;
pub(crate) const N_THROW_TYPE_ERROR: u32 = 525;
pub(crate) const N_ERR_STACK_GET: u32 = 522;
pub(crate) const N_ERR_STACK_SET: u32 = 523;
pub(crate) const N_ARR_ITER: u32 = 58;
pub(crate) const N_ARR_FIND: u32 = 125;
pub(crate) const N_ARR_FIND_INDEX: u32 = 126;
pub(crate) const N_ARR_SOME: u32 = 127;
pub(crate) const N_ARR_EVERY: u32 = 128;
pub(crate) const N_ARR_AT: u32 = 129;
pub(crate) const N_ARR_FLAT: u32 = 130;
pub(crate) const N_ARR_FLAT_MAP: u32 = 131;
pub(crate) const N_ARR_REDUCE_RIGHT: u32 = 272;
pub(crate) const N_ARR_LAST_INDEX_OF: u32 = 273;
pub(crate) const N_ARR_FIND_LAST: u32 = 274;
pub(crate) const N_ARR_FIND_LAST_INDEX: u32 = 275;
pub(crate) const N_ARR_REVERSE: u32 = 276;
pub(crate) const N_ARR_FILL: u32 = 277;
pub(crate) const N_ARR_COPY_WITHIN: u32 = 278;
pub(crate) const N_ARR_KEYS: u32 = 279;
pub(crate) const N_ARR_ENTRIES: u32 = 280;
pub(crate) const N_ARR_SPLICE: u32 = 281;
pub(crate) const N_ARR_SORT: u32 = 282;
pub(crate) const N_ARR_WITH: u32 = 283;
pub(crate) const N_ARR_TO_REVERSED: u32 = 284;
pub(crate) const N_ARR_TO_SORTED: u32 = 285;
pub(crate) const N_ARR_TO_SPLICED: u32 = 286;
pub(crate) const N_ARR_TO_STRING: u32 = 337;
pub(crate) const N_OBJ_FREEZE: u32 = 338;
pub(crate) const N_OBJ_IS_FROZEN: u32 = 339;
pub(crate) const N_OBJ_SEAL: u32 = 340;
pub(crate) const N_OBJ_IS_SEALED: u32 = 341;
pub(crate) const SET_OP_UNION: u8 = 0;
pub(crate) const SET_OP_INTERSECTION: u8 = 1;
pub(crate) const SET_OP_DIFFERENCE: u8 = 2;
pub(crate) const SET_OP_SYM_DIFF: u8 = 3;
pub(crate) const SET_OP_IS_SUBSET: u8 = 4;
pub(crate) const SET_OP_IS_SUPERSET: u8 = 5;
pub(crate) const SET_OP_IS_DISJOINT: u8 = 6;
pub(crate) const N_SET_UNION: u32 = 342;
pub(crate) const N_SET_INTERSECTION: u32 = 343;
pub(crate) const N_SET_DIFFERENCE: u32 = 344;
pub(crate) const N_SET_SYM_DIFF: u32 = 345;
pub(crate) const N_SET_IS_SUBSET: u32 = 346;
pub(crate) const N_SET_IS_SUPERSET: u32 = 347;
pub(crate) const N_SET_IS_DISJOINT: u32 = 348;
pub(crate) const N_MAP_GET_OR_INSERT: u32 = 349;
pub(crate) const N_MAP_GET_OR_INSERT_COMPUTED: u32 = 350;
pub(crate) const N_STR_AT: u32 = 351;
pub(crate) const N_STR_TRIM_START: u32 = 352;
pub(crate) const N_STR_TRIM_END: u32 = 353;
pub(crate) const N_STR_FROM_CODE_POINT: u32 = 354;
pub(crate) const N_STR_FROM_CHAR_CODE: u32 = 355;
pub(crate) const N_STR_PAD_START: u32 = 474;
pub(crate) const N_STR_PAD_END: u32 = 475;
pub(crate) const N_STR_REPEAT: u32 = 476;
pub(crate) const N_STR_CODE_POINT_AT: u32 = 477;
pub(crate) const N_STR_LOCALE_COMPARE: u32 = 478;
pub(crate) const N_STR_RAW: u32 = 479;
pub(crate) const N_STR_ITER: u32 = 881;
pub(crate) const N_GEN_NEXT: u32 = 356;
pub(crate) const N_GEN_RETURN: u32 = 357;
pub(crate) const N_GEN_THROW: u32 = 358;
pub(crate) const N_ITER_IDENTITY: u32 = 359;
pub(crate) const N_ITERATOR_CTOR: u32 = 367;
pub(crate) const N_ITERATOR_FROM: u32 = 368;
pub(crate) const N_ITER_MAP: u32 = 369;
pub(crate) const N_ITER_FILTER: u32 = 370;
pub(crate) const N_ITER_TAKE: u32 = 371;
pub(crate) const N_ITER_DROP: u32 = 372;
pub(crate) const N_ITER_FLATMAP: u32 = 373;
pub(crate) const N_ITER_REDUCE: u32 = 374;
pub(crate) const N_ITER_FOREACH: u32 = 375;
pub(crate) const N_ITER_SOME: u32 = 376;
pub(crate) const N_ITER_EVERY: u32 = 377;
pub(crate) const N_ITER_FIND: u32 = 378;
pub(crate) const N_ITER_TOARRAY: u32 = 379;
pub(crate) const N_ITER_DISPOSE: u32 = 836;
pub(crate) const N_ITER_CTOR_GET: u32 = 838;
pub(crate) const N_ITER_CTOR_SET: u32 = 839;
pub(crate) const N_ITER_TAG_GET: u32 = 840;
pub(crate) const N_ITER_TAG_SET: u32 = 841;
pub(crate) const N_ITER_HELPER_NEXT: u32 = 380;
pub(crate) const N_ITER_HELPER_RETURN: u32 = 381;
pub(crate) const N_DATE_CTOR: u32 = 287;
pub(crate) const N_DATE_NOW: u32 = 288;
pub(crate) const N_DATE_UTC: u32 = 289;
pub(crate) const N_DATE_PARSE: u32 = 290;
pub(crate) const N_DATE_GET_TIME: u32 = 291;
pub(crate) const N_DATE_VALUE_OF: u32 = 292;
pub(crate) const N_DATE_GET_FULL_YEAR: u32 = 293;
pub(crate) const N_DATE_GET_MONTH: u32 = 294;
pub(crate) const N_DATE_GET_DATE: u32 = 295;
pub(crate) const N_DATE_GET_DAY: u32 = 296;
pub(crate) const N_DATE_GET_HOURS: u32 = 297;
pub(crate) const N_DATE_GET_MINUTES: u32 = 298;
pub(crate) const N_DATE_GET_SECONDS: u32 = 299;
pub(crate) const N_DATE_GET_MS: u32 = 300;
pub(crate) const N_DATE_GET_UTC_FULL_YEAR: u32 = 301;
pub(crate) const N_DATE_GET_UTC_MONTH: u32 = 302;
pub(crate) const N_DATE_GET_UTC_DATE: u32 = 303;
pub(crate) const N_DATE_GET_UTC_DAY: u32 = 304;
pub(crate) const N_DATE_GET_UTC_HOURS: u32 = 305;
pub(crate) const N_DATE_GET_UTC_MINUTES: u32 = 306;
pub(crate) const N_DATE_GET_UTC_SECONDS: u32 = 307;
pub(crate) const N_DATE_GET_UTC_MS: u32 = 308;
pub(crate) const N_DATE_GET_TZ_OFFSET: u32 = 309;
pub(crate) const N_DATE_GET_YEAR: u32 = 310;
pub(crate) const N_DATE_SET_TIME: u32 = 311;
pub(crate) const N_DATE_SET_MS: u32 = 312;
pub(crate) const N_DATE_SET_SECONDS: u32 = 313;
pub(crate) const N_DATE_SET_MINUTES: u32 = 314;
pub(crate) const N_DATE_SET_HOURS: u32 = 315;
pub(crate) const N_DATE_SET_DATE: u32 = 316;
pub(crate) const N_DATE_SET_MONTH: u32 = 317;
pub(crate) const N_DATE_SET_FULL_YEAR: u32 = 318;
pub(crate) const N_DATE_SET_UTC_MS: u32 = 319;
pub(crate) const N_DATE_SET_UTC_SECONDS: u32 = 320;
pub(crate) const N_DATE_SET_UTC_MINUTES: u32 = 321;
pub(crate) const N_DATE_SET_UTC_HOURS: u32 = 322;
pub(crate) const N_DATE_SET_UTC_DATE: u32 = 323;
pub(crate) const N_DATE_SET_UTC_MONTH: u32 = 324;
pub(crate) const N_DATE_SET_UTC_FULL_YEAR: u32 = 325;
pub(crate) const N_DATE_SET_YEAR: u32 = 326;
pub(crate) const N_DATE_TO_STRING: u32 = 327;
pub(crate) const N_DATE_TO_DATE_STRING: u32 = 328;
pub(crate) const N_DATE_TO_TIME_STRING: u32 = 329;
pub(crate) const N_DATE_TO_ISO: u32 = 330;
pub(crate) const N_DATE_TO_UTC_STRING: u32 = 331;
pub(crate) const N_DATE_TO_JSON: u32 = 332;
pub(crate) const N_DATE_TO_LOCALE_STRING: u32 = 333;
pub(crate) const N_DATE_TO_LOCALE_DATE: u32 = 334;
pub(crate) const N_DATE_TO_LOCALE_TIME: u32 = 335;
pub(crate) const N_DATE_TO_PRIMITIVE: u32 = 336;
pub(crate) const N_WEAKMAP: u32 = 132;
pub(crate) const N_WEAKREF: u32 = 500;
pub(crate) const N_WEAKREF_DEREF: u32 = 501;
pub(crate) const N_FINALREG: u32 = 502;
pub(crate) const N_FINALREG_REGISTER: u32 = 503;
pub(crate) const N_FINALREG_UNREGISTER: u32 = 504;
pub(crate) const N_WEAKMAP_DELETE: u32 = 133;
pub(crate) const N_WEAKMAP_GET: u32 = 134;
pub(crate) const N_WEAKMAP_GET_OR_INSERT: u32 = 135;
pub(crate) const N_WEAKMAP_GET_OR_INSERT_COMPUTED: u32 = 136;
pub(crate) const N_WEAKMAP_HAS: u32 = 137;
pub(crate) const N_WEAKMAP_SET: u32 = 138;
pub(crate) const N_WEAKSET: u32 = 139;
pub(crate) const N_WEAKSET_ADD: u32 = 140;
pub(crate) const N_WEAKSET_DELETE: u32 = 141;
pub(crate) const N_WEAKSET_HAS: u32 = 142;
pub(crate) const N_ARRAY_BUFFER: u32 = 143;
pub(crate) const N_ARRAY_BUFFER_IS_VIEW: u32 = 144;
pub(crate) const N_AB_BYTE_LENGTH: u32 = 145;
pub(crate) const N_AB_MAX_BYTE_LENGTH: u32 = 146;
pub(crate) const N_AB_RESIZABLE: u32 = 147;
pub(crate) const N_AB_DETACHED: u32 = 148;
pub(crate) const N_AB_IMMUTABLE: u32 = 842;
pub(crate) const N_AB_SLICE_IMMUTABLE: u32 = 843;
pub(crate) const N_TA_TAG_GET: u32 = 844;
pub(crate) const N_AB_SLICE: u32 = 149;
pub(crate) const N_AB_RESIZE: u32 = 150;
pub(crate) const N_AB_TRANSFER: u32 = 151;
pub(crate) const N_AB_TRANSFER_FIXED: u32 = 152;
pub(crate) const N_AB_TRANSFER_IMMUTABLE: u32 = 837;
pub(crate) const N_TYPED_ARRAY: u32 = 153;
pub(crate) const N_TA_BUFFER: u32 = 154;
pub(crate) const N_TA_BYTE_LENGTH: u32 = 155;
pub(crate) const N_TA_BYTE_OFFSET: u32 = 156;
pub(crate) const N_TA_LENGTH: u32 = 157;
pub(crate) const N_TA_AT: u32 = 158;
pub(crate) const N_TA_SET: u32 = 159;
pub(crate) const N_TA_SUBARRAY: u32 = 160;
pub(crate) const N_TA_SLICE: u32 = 161;
pub(crate) const N_TA_FILL: u32 = 162;
pub(crate) const N_TA_JOIN: u32 = 163;
pub(crate) const N_TA_REVERSE: u32 = 164;
pub(crate) const N_TA_INDEX_OF: u32 = 165;
pub(crate) const N_TA_INCLUDES: u32 = 166;
pub(crate) const N_TA_FOR_EACH: u32 = 167;
pub(crate) const N_TA_VALUES: u32 = 168;
pub(crate) const N_TA_KEYS: u32 = 175;
pub(crate) const N_TA_ENTRIES: u32 = 176;
pub(crate) const N_TA_MAP: u32 = 177;
pub(crate) const N_TA_FILTER: u32 = 178;
pub(crate) const N_TA_REDUCE: u32 = 179;
pub(crate) const N_TA_REDUCE_RIGHT: u32 = 180;
pub(crate) const N_TA_SORT: u32 = 181;
pub(crate) const N_TA_FIND: u32 = 182;
pub(crate) const N_TA_FIND_INDEX: u32 = 183;
pub(crate) const N_TA_SOME: u32 = 184;
pub(crate) const N_TA_EVERY: u32 = 185;
pub(crate) const N_TA_FROM: u32 = 186;
pub(crate) const N_TA_OF: u32 = 187;
pub(crate) const N_TA_COPY_WITHIN: u32 = 188;
pub(crate) const N_TA_FIND_LAST: u32 = 189;
pub(crate) const N_TA_FIND_LAST_INDEX: u32 = 190;
pub(crate) const N_TA_LAST_INDEX_OF: u32 = 191;
pub(crate) const N_TA_TO_REVERSED: u32 = 192;
pub(crate) const N_TA_TO_SORTED: u32 = 193;
pub(crate) const N_TA_WITH: u32 = 194;
pub(crate) const N_PROMISE: u32 = 195;
pub(crate) const N_PROMISE_RESOLVE: u32 = 196;
pub(crate) const N_PROMISE_REJECT: u32 = 197;
pub(crate) const N_PROMISE_THEN: u32 = 198;
pub(crate) const N_PROMISE_CATCH: u32 = 199;
pub(crate) const N_PROMISE_RESOLVE_FUNCTION: u32 = 200;
pub(crate) const N_PROMISE_REJECT_FUNCTION: u32 = 201;
pub(crate) const N_PROMISE_CAPABILITY_EXECUTOR: u32 = 202;
pub(crate) const N_OBJ_IS_PROTO_OF: u32 = 203;
pub(crate) const N_OBJ_PROP_IS_ENUM: u32 = 204;
pub(crate) const N_OBJ_TO_LOCALE_STRING: u32 = 205;
pub(crate) const N_OBJ_GET_OWN_NAMES: u32 = 206;
pub(crate) const N_OBJ_GET_OWN_DESC: u32 = 207;
pub(crate) const N_NUM_IS_FINITE: u32 = 208;
pub(crate) const N_NUM_IS_NAN: u32 = 209;
pub(crate) const N_NUM_IS_INTEGER: u32 = 210;
pub(crate) const N_NUM_IS_SAFE_INTEGER: u32 = 211;
pub(crate) const N_NUM_PARSE_FLOAT: u32 = 212;
pub(crate) const N_NUM_PARSE_INT: u32 = 213;
pub(crate) const N_NUM_TO_FIXED: u32 = 214;
pub(crate) const N_NUM_TO_EXPONENTIAL: u32 = 803;
pub(crate) const N_NUM_TO_PRECISION: u32 = 804;

// Promise combinator ids continue after the object, Symbol, and Promise-species
// ids already installed on main; native ids are stable across heap snapshots.
pub(crate) const N_AGGREGATE_ERROR: u32 = 227;
pub(crate) const N_PROMISE_ALL: u32 = 228;
pub(crate) const N_PROMISE_ALLSETTLED: u32 = 229;
pub(crate) const N_PROMISE_ALL_KEYED: u32 = 834;
pub(crate) const N_PROMISE_ALL_SETTLED_KEYED: u32 = 835;
pub(crate) const N_PROMISE_ANY: u32 = 230;
pub(crate) const N_PROMISE_RACE: u32 = 231;
pub(crate) const N_PROMISE_TRY: u32 = 232;
pub(crate) const N_PROMISE_WITHRESOLVERS: u32 = 233;
pub(crate) const N_PROMISE_FINALLY: u32 = 234;
pub(crate) const N_PROMISE_ALL_ELEMENT: u32 = 235;
pub(crate) const N_PROMISE_SETTLED_FULFILL_ELEMENT: u32 = 236;
pub(crate) const N_PROMISE_SETTLED_REJECT_ELEMENT: u32 = 237;
pub(crate) const N_PROMISE_ANY_ELEMENT: u32 = 238;
pub(crate) const N_PROMISE_FINALLY_THEN: u32 = 239;
pub(crate) const N_PROMISE_FINALLY_CATCH: u32 = 240;
pub(crate) const N_PROMISE_VALUE_THUNK: u32 = 241;
pub(crate) const N_PROMISE_REASON_THROWER: u32 = 242;
pub(crate) const N_DATA_VIEW: u32 = 169;
pub(crate) const N_DV_BUFFER: u32 = 170;
pub(crate) const N_DV_BYTE_LENGTH: u32 = 171;
pub(crate) const N_DV_BYTE_OFFSET: u32 = 172;
pub(crate) const N_DV_GET: u32 = 173;
pub(crate) const N_DV_SET: u32 = 174;
pub(crate) const N_STORAGE: u32 = 243;
pub(crate) const N_STORAGE_LENGTH: u32 = 244;
pub(crate) const N_STORAGE_KEY: u32 = 245;
pub(crate) const N_STORAGE_GET: u32 = 246;
pub(crate) const N_STORAGE_SET: u32 = 247;
pub(crate) const N_STORAGE_REMOVE: u32 = 248;
pub(crate) const N_STORAGE_CLEAR: u32 = 249;
pub(crate) const N_WINDOW_STORAGE: u32 = 250;

/// `document.createElement`.
pub(crate) const N_DOM_CREATE_ELEMENT: u32 = 480;

/// `document.createTextNode`.
pub(crate) const N_DOM_CREATE_TEXT: u32 = 481;

/// `document.getElementById`.
pub(crate) const N_DOM_GET_BY_ID: u32 = 482;

/// `Node.appendChild`.
pub(crate) const N_DOM_APPEND_CHILD: u32 = 483;

/// `Node.removeChild`.
pub(crate) const N_DOM_REMOVE_CHILD: u32 = 484;

/// `Element.setAttribute`.
pub(crate) const N_DOM_SET_ATTRIBUTE: u32 = 485;

/// `Element.getAttribute`.
pub(crate) const N_DOM_GET_ATTRIBUTE: u32 = 486;

/// `Element.id` getter.
pub(crate) const N_DOM_ID: u32 = 487;
pub(crate) const N_DOM_ID_SET: u32 = 982;

/// `Node.textContent` getter.
pub(crate) const N_DOM_TEXT_CONTENT: u32 = 488;

/// `Node.textContent` setter.
pub(crate) const N_DOM_TEXT_CONTENT_SET: u32 = 489;

/// `Node.nodeType` getter.
pub(crate) const N_DOM_NODE_TYPE: u32 = 490;

/// `Node.nodeName` getter.
pub(crate) const N_DOM_NODE_NAME: u32 = 491;

/// `Node.parentNode` getter.
pub(crate) const N_DOM_PARENT: u32 = 492;

/// `Node.childNodes` getter.
pub(crate) const N_DOM_CHILD_NODES: u32 = 493;

/// `Node.firstChild` getter.
pub(crate) const N_DOM_FIRST_CHILD: u32 = 494;

/// `Node.nextSibling` getter.
pub(crate) const N_DOM_NEXT_SIBLING: u32 = 495;

/// `document.documentElement` getter.
pub(crate) const N_DOM_DOCUMENT_ELEMENT: u32 = 496;

/// `document.body` getter.
pub(crate) const N_DOM_BODY: u32 = 497;

/// `Document.head` getter.
pub(crate) const N_DOM_HEAD: u32 = 891;

/// `new Document()` (WHATWG DOM §4.5): an empty XML document with no browsing
/// context.
pub(crate) const N_DOM_DOCUMENT_CTOR: u32 = 3160;

/// `Document.URL` getter.
pub(crate) const N_DOM_URL: u32 = 3161;

/// `Document.documentURI` getter.
pub(crate) const N_DOM_DOCUMENT_URI: u32 = 3162;

/// `Document.compatMode` getter.
pub(crate) const N_DOM_COMPAT_MODE: u32 = 3163;

/// `Document.characterSet` getter (also `charset` and `inputEncoding`).
pub(crate) const N_DOM_CHARACTER_SET: u32 = 3164;

/// `Document.contentType` getter.
pub(crate) const N_DOM_CONTENT_TYPE: u32 = 3165;

/// `Document.referrer` getter (WHATWG HTML §3.1.3).
pub(crate) const N_DOM_REFERRER: u32 = 3166;

/// `Document.defaultView` getter (WHATWG HTML §7.3.1).
pub(crate) const N_DOM_DEFAULT_VIEW: u32 = 3167;

/// `Document.domain` getter (WHATWG HTML §7.5.1).
pub(crate) const N_DOM_DOMAIN: u32 = 24_002;

/// `Document.domain` setter (WHATWG HTML §7.5.1).
pub(crate) const N_DOM_DOMAIN_SET: u32 = 24_003;

/// `Document.scrollingElement` getter (CSSOM View §6.2).
pub(crate) const N_DOM_SCROLLING_ELEMENT: u32 = 24_004;

/// `HTMLSelectElement.add(element, before)` (WHATWG HTML §4.10.7).
pub(crate) const N_DOM_SELECT_ADD: u32 = 24_005;

/// `HTMLSelectElement.remove(index)` (WHATWG HTML §4.10.7).
pub(crate) const N_DOM_SELECT_REMOVE: u32 = 24_006;

/// `HTMLSelectElement.item(index)` (WHATWG HTML §4.10.7).
pub(crate) const N_DOM_SELECT_ITEM: u32 = 24_007;

/// `HTMLSelectElement.namedItem(name)` (WHATWG HTML §4.10.7).
pub(crate) const N_DOM_SELECT_NAMED_ITEM: u32 = 24_008;

/// `Element.scroll` / `Element.scrollTo` (CSSOM View §6.5).
pub(crate) const N_DOM_ELEMENT_SCROLL: u32 = 24_009;

/// `Element.scrollBy` (CSSOM View §6.5).
pub(crate) const N_DOM_ELEMENT_SCROLL_BY: u32 = 24_010;

/// `Element.scrollIntoView` (CSSOM View §6.5).
pub(crate) const N_DOM_ELEMENT_SCROLL_INTO_VIEW: u32 = 24_011;

/// `Document.hasFocus` (WHATWG HTML §6.6.2).
pub(crate) const N_DOM_DOC_HAS_FOCUS: u32 = 24_012;

/// `HTMLElement.title` getter/setter (WHATWG HTML §3.2.6.1).
pub(crate) const N_DOM_HTML_TITLE: u32 = 24_013;
pub(crate) const N_DOM_HTML_TITLE_SET: u32 = 24_014;

/// `HTMLElement.lang` getter/setter (WHATWG HTML §3.2.6.2).
pub(crate) const N_DOM_HTML_LANG: u32 = 24_015;
pub(crate) const N_DOM_HTML_LANG_SET: u32 = 24_016;

/// `HTMLElement.dir` getter/setter (WHATWG HTML §3.2.6.4).
pub(crate) const N_DOM_HTML_DIR: u32 = 24_017;
pub(crate) const N_DOM_HTML_DIR_SET: u32 = 24_018;

/// `HTMLElement.hidden` getter/setter (WHATWG HTML §6.1).
pub(crate) const N_DOM_HTML_HIDDEN: u32 = 24_019;
pub(crate) const N_DOM_HTML_HIDDEN_SET: u32 = 24_020;

/// `HTMLElement.accessKey` getter/setter (WHATWG HTML §6.7.2).
pub(crate) const N_DOM_HTML_ACCESS_KEY: u32 = 24_021;
pub(crate) const N_DOM_HTML_ACCESS_KEY_SET: u32 = 24_022;

/// `HTMLElement.nonce` getter/setter (WHATWG HTML §3.2.6.6).
pub(crate) const N_DOM_HTML_NONCE: u32 = 24_023;
pub(crate) const N_DOM_HTML_NONCE_SET: u32 = 24_024;

/// `Node.compareDocumentPosition(other)` (WHATWG DOM §4.4).
pub(crate) const N_DOM_COMPARE_DOCUMENT_POSITION: u32 = 24_025;

/// `HTMLLinkElement`/`HTMLAnchorElement` reflected attributes (WHATWG HTML §4.2.4, §4.5.1).
pub(crate) const N_DOM_HREFLANG: u32 = 24_026;
pub(crate) const N_DOM_HREFLANG_SET: u32 = 24_027;
pub(crate) const N_DOM_REL: u32 = 24_028;
pub(crate) const N_DOM_REL_SET: u32 = 24_029;
pub(crate) const N_DOM_MEDIA: u32 = 24_030;
pub(crate) const N_DOM_MEDIA_SET: u32 = 24_031;
pub(crate) const N_DOM_CROSS_ORIGIN: u32 = 24_032;
pub(crate) const N_DOM_CROSS_ORIGIN_SET: u32 = 24_033;
pub(crate) const N_DOM_INTEGRITY: u32 = 24_034;
pub(crate) const N_DOM_INTEGRITY_SET: u32 = 24_035;
pub(crate) const N_DOM_REFERRER_POLICY: u32 = 24_036;
pub(crate) const N_DOM_REFERRER_POLICY_SET: u32 = 24_037;
pub(crate) const N_DOM_DOWNLOAD: u32 = 24_038;
pub(crate) const N_DOM_DOWNLOAD_SET: u32 = 24_039;
pub(crate) const N_DOM_PING: u32 = 24_040;
pub(crate) const N_DOM_PING_SET: u32 = 24_041;
pub(crate) const N_DOM_LINK_AS: u32 = 24_042;
pub(crate) const N_DOM_LINK_AS_SET: u32 = 24_043;

/// `Element.relList` getter (WHATWG HTML §4.6).
pub(crate) const N_DOM_REL_LIST: u32 = 3170;

/// `Element.sizes` getter (WHATWG HTML §4.6).
pub(crate) const N_DOM_SIZES: u32 = 3171;

/// `Element.sandbox` getter (WHATWG HTML §4.6).
pub(crate) const N_DOM_SANDBOX: u32 = 3172;

/// `Element.htmlFor` getter (WHATWG HTML §4.6).
pub(crate) const N_DOM_HTML_FOR: u32 = 3173;

/// `Element.part` getter; also the `[PutForwards=value]` setter target.
pub(crate) const N_DOM_PART: u32 = 24_000;

/// `Element.part` setter (`[PutForwards=value]`).
pub(crate) const N_DOM_PART_SET: u32 = 24_001;

/// `HTMLDialogElement.open` getter/setter (WHATWG HTML §4.11).
pub(crate) const N_DOM_DIALOG_OPEN: u32 = 3174;
pub(crate) const N_DOM_DIALOG_OPEN_SET: u32 = 3175;

/// `HTMLIFrameElement.src` getter/setter (WHATWG HTML §4.8).
pub(crate) const N_DOM_IFRAME_SRC: u32 = 3176;
pub(crate) const N_DOM_IFRAME_SRC_SET: u32 = 3177;

/// `blocking` DOMTokenList reflection (WHATWG HTML §4.6).
pub(crate) const N_DOM_BLOCKING: u32 = 24_050;

/// `HTMLImageElement.alt` getter/setter (WHATWG HTML §4.8.4).
pub(crate) const N_DOM_IMG_ALT: u32 = 3237;
pub(crate) const N_DOM_IMG_ALT_SET: u32 = 3238;

/// `HTMLImageElement.srcset` getter/setter.
pub(crate) const N_DOM_IMG_SRCSET: u32 = 3239;
pub(crate) const N_DOM_IMG_SRCSET_SET: u32 = 3240;

/// `HTMLImageElement.width` unsigned-long reflection.
pub(crate) const N_DOM_IMG_WIDTH: u32 = 3241;
pub(crate) const N_DOM_IMG_WIDTH_SET: u32 = 3242;

/// `HTMLImageElement.height` unsigned-long reflection.
pub(crate) const N_DOM_IMG_HEIGHT: u32 = 3243;
pub(crate) const N_DOM_IMG_HEIGHT_SET: u32 = 3244;

/// `HTMLIFrameElement` / `HTMLObjectElement` `contentDocument` and `contentWindow` getters.
pub(crate) const N_DOM_CONTENT_DOCUMENT: u32 = 3178;
pub(crate) const N_DOM_CONTENT_WINDOW: u32 = 3179;

/// `HTMLObjectElement.data` getter/setter (WHATWG HTML §4.8.7).
pub(crate) const N_DOM_OBJECT_DATA: u32 = 3180;
pub(crate) const N_DOM_OBJECT_DATA_SET: u32 = 3181;

/// `HTMLCanvasElement.getContext` (WHATWG HTML, the `canvas` element).
pub(crate) const N_CANVAS_GET_CONTEXT: u32 = 3080;

/// `HTMLCanvasElement.width` getter.
pub(crate) const N_CANVAS_WIDTH: u32 = 3081;

/// `HTMLCanvasElement.width` setter.
pub(crate) const N_CANVAS_WIDTH_SET: u32 = 3082;

/// `HTMLCanvasElement.height` getter.
pub(crate) const N_CANVAS_HEIGHT: u32 = 3083;

/// `HTMLCanvasElement.height` setter.
pub(crate) const N_CANVAS_HEIGHT_SET: u32 = 3084;

/// `CanvasRenderingContext2D.fillStyle` getter.
pub(crate) const N_CANVAS_FILL_STYLE: u32 = 3085;

/// `CanvasRenderingContext2D.fillStyle` setter.
pub(crate) const N_CANVAS_FILL_STYLE_SET: u32 = 3086;

/// `CanvasRenderingContext2D.fillRect`.
pub(crate) const N_CANVAS_FILL_RECT: u32 = 3087;

/// `CanvasRenderingContext2D.getContextAttributes`.
pub(crate) const N_CANVAS_GET_CONTEXT_ATTRIBUTES: u32 = 3088;

/// `CanvasRenderingContext2D.clearRect`.
pub(crate) const N_CANVAS_CLEAR_RECT: u32 = 3089;

/// `CanvasRenderingContext2D.getImageData`.
pub(crate) const N_CANVAS_GET_IMAGE_DATA: u32 = 3090;

/// `CanvasRenderingContext2D.createImageData`.
pub(crate) const N_CANVAS_CREATE_IMAGE_DATA: u32 = 3091;

/// `CanvasRenderingContext2D.putImageData`.
pub(crate) const N_CANVAS_PUT_IMAGE_DATA: u32 = 3092;

/// `new ImageData(...)` constructor.
pub(crate) const N_IMAGE_DATA_CTOR: u32 = 3093;

/// Window-linked `on*` getters/setters for body/frameset/window (WHATWG HTML
/// §7.4.1), in [`BODY_HANDLER_ATTRS`] order: `onblur`, `onerror`,
/// `onfocus`, `onload`, `onscroll`, `onresize` getters then setters.
pub(crate) const N_EVENT_HANDLER_GET_BASE: u32 = 3220;
pub(crate) const N_EVENT_HANDLER_SET_BASE: u32 = 3230;

/// `Document.createDocumentFragment`.
pub(crate) const N_DOM_CREATE_FRAGMENT: u32 = 930;

/// `Document.createComment`.
pub(crate) const N_DOM_CREATE_COMMENT: u32 = 931;

/// `Document.createDocumentType`.
pub(crate) const N_DOM_CREATE_DOCUMENT_TYPE: u32 = 932;

/// `Document.doctype`.
pub(crate) const N_DOM_DOCTYPE: u32 = 933;

/// `Node.insertBefore`.
pub(crate) const N_DOM_INSERT_BEFORE: u32 = 934;

/// `Node.replaceChild`.
pub(crate) const N_DOM_REPLACE_CHILD: u32 = 935;

/// `Node.cloneNode`.
pub(crate) const N_DOM_CLONE_NODE: u32 = 936;

/// HTMLTemplateElement.content (WHATWG HTML §4.12.3).
pub(crate) const N_DOM_TEMPLATE_CONTENT: u32 = 2335;

/// `Node.contains`.
pub(crate) const N_DOM_CONTAINS: u32 = 937;

/// `Node.remove`.
pub(crate) const N_DOM_REMOVE: u32 = 938;

/// `Node.hasChildNodes`.
pub(crate) const N_DOM_HAS_CHILD_NODES: u32 = 939;

/// `Node.isConnected`.
pub(crate) const N_DOM_IS_CONNECTED: u32 = 940;

/// `Node.parentElement`.
pub(crate) const N_DOM_PARENT_ELEMENT: u32 = 941;

/// `Node.children`.
pub(crate) const N_DOM_CHILDREN: u32 = 942;

/// `Node.childElementCount`.
pub(crate) const N_DOM_CHILD_ELEMENT_COUNT: u32 = 943;

/// `Node.firstElementChild`.
pub(crate) const N_DOM_FIRST_ELEMENT_CHILD: u32 = 944;

/// `Node.lastElementChild`.
pub(crate) const N_DOM_LAST_ELEMENT_CHILD: u32 = 945;

/// `Node.nextElementSibling`.
pub(crate) const N_DOM_NEXT_ELEMENT_SIBLING: u32 = 946;

/// `Node.previousElementSibling`.
pub(crate) const N_DOM_PREVIOUS_ELEMENT_SIBLING: u32 = 947;

/// `Node.previousSibling`.
pub(crate) const N_DOM_PREVIOUS_SIBLING: u32 = 948;

/// `Node.lastChild`.
pub(crate) const N_DOM_LAST_CHILD: u32 = 949;

/// `ParentNode.append`.
pub(crate) const N_DOM_APPEND: u32 = 950;

/// `ParentNode.prepend`.
pub(crate) const N_DOM_PREPEND: u32 = 951;

/// `ParentNode.replaceChildren`.
pub(crate) const N_DOM_REPLACE_CHILDREN: u32 = 952;

/// `CharacterData.data` for `Text` and `Comment`.
pub(crate) const N_DOM_DATA: u32 = 953;

/// `DocumentType.publicId`.
pub(crate) const N_DOM_DOCTYPE_PUBLIC_ID: u32 = 954;

/// `DocumentType.systemId`.
pub(crate) const N_DOM_DOCTYPE_SYSTEM_ID: u32 = 955;

/// `ParentNode.querySelector`.
pub(crate) const N_DOM_QUERY_SELECTOR: u32 = 956;

/// `ParentNode.querySelectorAll`.
pub(crate) const N_DOM_QUERY_SELECTOR_ALL: u32 = 957;

/// `Element.matches`.
pub(crate) const N_DOM_MATCHES: u32 = 958;

/// `Element.closest`.
pub(crate) const N_DOM_CLOSEST: u32 = 959;

/// `getElementsByTagName`.
pub(crate) const N_DOM_GET_BY_TAG_NAME: u32 = 960;

/// `getElementsByClassName`.
pub(crate) const N_DOM_GET_BY_CLASS_NAME: u32 = 961;

/// `getElementById` scoped to an element's descendants.
pub(crate) const N_DOM_GET_BY_ID_IN: u32 = 962;

/// `Element.innerHTML` getter.
pub(crate) const N_DOM_INNER_HTML: u32 = 963;

/// `Element.innerHTML` setter.
pub(crate) const N_DOM_INNER_HTML_SET: u32 = 964;

/// `Element.outerHTML` getter.
pub(crate) const N_DOM_OUTER_HTML: u32 = 965;

/// `Element.tagName`.
pub(crate) const N_DOM_TAG_NAME: u32 = 966;

/// `Element.localName`.
pub(crate) const N_DOM_LOCAL_NAME: u32 = 967;

/// `Element.namespaceURI`.
pub(crate) const N_DOM_NAMESPACE_URI: u32 = 968;

/// `Element.prefix` / `Node.prefix`.
pub(crate) const N_DOM_PREFIX: u32 = 969;

/// `Node.ownerDocument`.
pub(crate) const N_DOM_OWNER_DOCUMENT: u32 = 970;

/// `Element.className` getter.
pub(crate) const N_DOM_CLASS_NAME: u32 = 971;

/// `Element.className` setter.
pub(crate) const N_DOM_CLASS_NAME_SET: u32 = 972;

/// `Element.attributes`.
pub(crate) const N_DOM_ATTRIBUTES: u32 = 973;

/// `Element.hasAttribute`.
pub(crate) const N_DOM_HAS_ATTRIBUTE: u32 = 974;

/// `Element.removeAttribute`.
pub(crate) const N_DOM_REMOVE_ATTRIBUTE: u32 = 975;

/// `Element.getAttributeNames`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NAMES: u32 = 976;

/// `Element.toggleAttribute`.
pub(crate) const N_DOM_TOGGLE_ATTRIBUTE: u32 = 977;

/// `Node.nodeValue` getter.
pub(crate) const N_DOM_NODE_VALUE: u32 = 978;

/// `Node.nodeValue` setter.
pub(crate) const N_DOM_NODE_VALUE_SET: u32 = 979;

/// `Document.title` getter.
pub(crate) const N_DOM_TITLE: u32 = 980;

/// `Document.title` setter.
pub(crate) const N_DOM_TITLE_SET: u32 = 981;

/// Web IDL interface object call/construct: always "Illegal constructor"
/// (WHATWG Web IDL §3.7.1).
pub(crate) const N_DOM_ILLEGAL_CTOR: u32 = 983;

/// `NodeList.prototype.length` / `HTMLCollection.prototype.length` getter.
pub(crate) const N_DOM_COLLECTION_LENGTH: u32 = 984;

/// `NodeList.prototype.item` / `HTMLCollection.prototype.item`.
pub(crate) const N_DOM_COLLECTION_ITEM: u32 = 985;

/// `HTMLCollection.prototype.namedItem`.
pub(crate) const N_DOM_COLLECTION_NAMED_ITEM: u32 = 986;

/// `NodeList.prototype.forEach`.
pub(crate) const N_DOM_NODE_LIST_FOR_EACH: u32 = 987;

/// `NodeList.prototype.values` and `[Symbol.iterator]`.
pub(crate) const N_DOM_NODE_LIST_VALUES: u32 = 988;

/// `NodeList.prototype.keys`.
pub(crate) const N_DOM_NODE_LIST_KEYS: u32 = 989;

/// `NodeList.prototype.entries`.
pub(crate) const N_DOM_NODE_LIST_ENTRIES: u32 = 990;

/// `new DocumentFragment()`, WHATWG DOM §4.12.
pub(crate) const N_DOM_FRAGMENT_CTOR: u32 = 991;

/// `new Text(data = "")`, WHATWG DOM §4.11.
pub(crate) const N_DOM_TEXT_CTOR: u32 = 992;

/// `new Comment(data = "")`, WHATWG DOM §4.14.
pub(crate) const N_DOM_COMMENT_CTOR: u32 = 993;

/// `CharacterData.data` setter.
pub(crate) const N_DOM_DATA_SET: u32 = 994;

/// `CharacterData.length`.
pub(crate) const N_DOM_DATA_LENGTH: u32 = 995;

/// `CharacterData.appendData(data)`.
pub(crate) const N_DOM_APPEND_DATA: u32 = 996;

/// `CharacterData.insertData(offset, data)`.
pub(crate) const N_DOM_INSERT_DATA: u32 = 997;

/// `CharacterData.deleteData(offset, count)`.
pub(crate) const N_DOM_DELETE_DATA: u32 = 998;

/// `CharacterData.replaceData(offset, count, data)`.
pub(crate) const N_DOM_REPLACE_DATA: u32 = 999;

/// `CharacterData.substringData(offset, count)`.
pub(crate) const N_DOM_SUBSTRING_DATA: u32 = 1000;

/// `ChildNode.before(...nodes)`.
pub(crate) const N_DOM_BEFORE: u32 = 1001;

/// `ChildNode.after(...nodes)`.
pub(crate) const N_DOM_AFTER: u32 = 1002;

/// `ChildNode.replaceWith(...nodes)`.
pub(crate) const N_DOM_REPLACE_WITH: u32 = 1003;

/// `Element.classList` getter; also the `[PutForwards=value]` setter target.
pub(crate) const N_DOM_CLASS_LIST: u32 = 1004;

/// `Element.classList` setter (`[PutForwards=value]`).
pub(crate) const N_DOM_CLASS_LIST_SET: u32 = 1005;

/// `DOMTokenList.length`.
pub(crate) const N_DOM_TOKEN_LIST_LENGTH: u32 = 1006;

/// `DOMTokenList.value` getter and `toString`.
pub(crate) const N_DOM_TOKEN_LIST_VALUE: u32 = 1007;

/// `DOMTokenList.value` setter.
pub(crate) const N_DOM_TOKEN_LIST_VALUE_SET: u32 = 1008;

/// `DOMTokenList.item(index)`.
pub(crate) const N_DOM_TOKEN_LIST_ITEM: u32 = 1009;

/// `DOMTokenList.contains(token)`.
pub(crate) const N_DOM_TOKEN_LIST_CONTAINS: u32 = 1010;

/// `DOMTokenList.add(...tokens)`.
pub(crate) const N_DOM_TOKEN_LIST_ADD: u32 = 1011;

/// `DOMTokenList.remove(...tokens)`.
pub(crate) const N_DOM_TOKEN_LIST_REMOVE: u32 = 1012;

/// `DOMTokenList.toggle(token, force)`.
pub(crate) const N_DOM_TOKEN_LIST_TOGGLE: u32 = 1013;

/// `DOMTokenList.replace(token, newToken)`.
pub(crate) const N_DOM_TOKEN_LIST_REPLACE: u32 = 1014;

/// `DOMTokenList.supports(token)` (WHATWG DOM §7.1).
pub(crate) const N_DOM_TOKEN_LIST_SUPPORTS: u32 = 3168;

/// `import.meta.resolve(specifier)` (WHATWG HTML §8.1.6.7.2).
pub(crate) const N_IMPORT_META_RESOLVE: u32 = 3169;

/// `DOMTokenList.forEach(callback, thisArg)`.
pub(crate) const N_DOM_TOKEN_LIST_FOR_EACH: u32 = 1015;

/// `DOMTokenList.prototype.values` / `keys` / `entries` / `@@iterator`.
pub(crate) const N_DOM_TOKEN_LIST_ITERATOR: u32 = 1016;

/// `Document.implementation`, WHATWG DOM §4.7.
pub(crate) const N_DOM_IMPLEMENTATION: u32 = 1017;

/// `DOMImplementation.hasFeature(feature, version)`.
pub(crate) const N_DOM_HAS_FEATURE: u32 = 1018;

/// `DOMImplementation.createDocumentType(name, publicId, systemId)`.
pub(crate) const N_DOM_IMPL_CREATE_DOCTYPE: u32 = 1019;

/// `DOMImplementation.createDocument(...)`: throws `NotSupportedError`.
pub(crate) const N_DOM_IMPL_CREATE_DOCUMENT: u32 = 1020;

/// `DOMImplementation.createHTMLDocument(title)`.
pub(crate) const N_DOM_IMPL_CREATE_HTML_DOCUMENT: u32 = 1021;

/// `Element.hasAttributes()`.
pub(crate) const N_DOM_HAS_ATTRIBUTES: u32 = 1022;

/// `Element.insertAdjacentElement(position, element)`.
pub(crate) const N_DOM_INSERT_ADJACENT_ELEMENT: u32 = 1023;

/// `Element.insertAdjacentText(position, text)`.
pub(crate) const N_DOM_INSERT_ADJACENT_TEXT: u32 = 1024;

/// `Element.insertAdjacentHTML(position, html)`.
pub(crate) const N_DOM_INSERT_ADJACENT_HTML: u32 = 1025;

/// `DOMTokenList.prototype.keys`.
pub(crate) const N_DOM_TOKEN_LIST_KEYS: u32 = 1026;

/// `DOMTokenList.prototype.entries`.
pub(crate) const N_DOM_TOKEN_LIST_ENTRIES: u32 = 1027;

/// `Document.createElementNS`.
pub(crate) const N_DOM_CREATE_ELEMENT_NS: u32 = 1028;

/// `Element.setAttributeNS`.
pub(crate) const N_DOM_SET_ATTRIBUTE_NS: u32 = 1029;

/// `Element.getAttributeNS`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NS: u32 = 1030;

/// `Element.removeAttributeNS`.
pub(crate) const N_DOM_REMOVE_ATTRIBUTE_NS: u32 = 1031;

/// `Element.hasAttributeNS`.
pub(crate) const N_DOM_HAS_ATTRIBUTE_NS: u32 = 1032;

/// `new MutationObserver(callback)`, WHATWG DOM §4.3.1.
pub(crate) const N_DOM_MUTATION_OBSERVER: u32 = 2800;

/// `MutationObserver.observe(target, options)`.
pub(crate) const N_DOM_OBSERVE: u32 = 2801;

/// `MutationObserver.disconnect()`.
pub(crate) const N_DOM_DISCONNECT: u32 = 2802;

/// `MutationObserver.takeRecords()`.
pub(crate) const N_DOM_TAKE_RECORDS: u32 = 2803;

/// `Attr.nodeType` (WHATWG DOM §4.9).
pub(crate) const N_DOM_ATTR_NODE_TYPE: u32 = 2900;

/// `Attr.nodeName`.
pub(crate) const N_DOM_ATTR_NODE_NAME: u32 = 2901;

/// `Attr.nodeValue` getter.
pub(crate) const N_DOM_ATTR_NODE_VALUE: u32 = 2902;

/// `Attr.nodeValue` setter.
pub(crate) const N_DOM_ATTR_NODE_VALUE_SET: u32 = 2903;

/// `Attr.textContent` getter.
pub(crate) const N_DOM_ATTR_TEXT_CONTENT: u32 = 2904;

/// `Attr.textContent` setter.
pub(crate) const N_DOM_ATTR_TEXT_CONTENT_SET: u32 = 2905;

/// `Attr.ownerDocument`.
pub(crate) const N_DOM_ATTR_OWNER_DOCUMENT: u32 = 2906;

/// `Attr.parentNode` and `Attr.parentElement`.
pub(crate) const N_DOM_ATTR_NULL_PARENT: u32 = 2907;

/// `Attr.previousSibling`, `nextSibling`, `firstChild`, and `lastChild`.
pub(crate) const N_DOM_ATTR_NULL_SIBLING: u32 = 2908;

/// `Attr.childNodes`.
pub(crate) const N_DOM_ATTR_CHILD_NODES: u32 = 2909;

/// `Attr.isConnected`.
pub(crate) const N_DOM_ATTR_IS_CONNECTED: u32 = 2910;

/// `Node.normalize()` (WHATWG DOM §4.4).
pub(crate) const N_DOM_NORMALIZE: u32 = 2911;

/// `Attr.cloneNode(deep)`.
pub(crate) const N_DOM_ATTR_CLONE_NODE: u32 = 2912;

/// `Node.isSameNode(other)`.
pub(crate) const N_DOM_IS_SAME_NODE: u32 = 2913;

/// `Node.isEqualNode(other)`.
pub(crate) const N_DOM_IS_EQUAL_NODE: u32 = 2914;

/// `Node.lookupNamespaceURI(prefix)`.
pub(crate) const N_DOM_LOOKUP_NAMESPACE_URI: u32 = 2915;

/// `Node.isDefaultNamespace(namespace)`.
pub(crate) const N_DOM_IS_DEFAULT_NAMESPACE: u32 = 2916;

/// `Text.splitText(offset)` (WHATWG DOM §4.11).
pub(crate) const N_DOM_SPLIT_TEXT: u32 = 2917;

/// `Document.importNode(node, deep)` (WHATWG DOM §4.5).
pub(crate) const N_DOM_IMPORT_NODE: u32 = 2940;

/// `Document.adoptNode(node)` (WHATWG DOM §4.5).
pub(crate) const N_DOM_ADOPT_NODE: u32 = 24_045;

/// `Document.createRange()`, WHATWG DOM §5.6.
pub(crate) const N_DOM_CREATE_RANGE: u32 = 1033;

/// `new Range()`, WHATWG DOM §5.6.
pub(crate) const N_DOM_RANGE_CTOR: u32 = 1034;

/// `new StaticRange(init)`, WHATWG DOM §5.5.
pub(crate) const N_DOM_STATIC_RANGE_CTOR: u32 = 1035;
pub(crate) const N_DOM_RANGE_START_CONTAINER: u32 = 1036;
pub(crate) const N_DOM_RANGE_START_OFFSET: u32 = 1037;
pub(crate) const N_DOM_RANGE_END_CONTAINER: u32 = 1038;
pub(crate) const N_DOM_RANGE_END_OFFSET: u32 = 1039;
pub(crate) const N_DOM_RANGE_COLLAPSED: u32 = 1040;

/// `Range.commonAncestorContainer`.
pub(crate) const N_DOM_RANGE_COMMON_ANCESTOR: u32 = 1041;

/// `Range.setStart(node, offset)`.
pub(crate) const N_DOM_RANGE_SET_START: u32 = 1042;

/// `Range.setEnd(node, offset)`.
pub(crate) const N_DOM_RANGE_SET_END: u32 = 1043;

/// `Range.setStartBefore(node)`.
pub(crate) const N_DOM_RANGE_SET_START_BEFORE: u32 = 1044;

/// `Range.setStartAfter(node)`.
pub(crate) const N_DOM_RANGE_SET_START_AFTER: u32 = 1045;

/// `Range.setEndBefore(node)`.
pub(crate) const N_DOM_RANGE_SET_END_BEFORE: u32 = 1046;

/// `Range.setEndAfter(node)`.
pub(crate) const N_DOM_RANGE_SET_END_AFTER: u32 = 1047;

/// `Range.collapse(toStart)`.
pub(crate) const N_DOM_RANGE_COLLAPSE: u32 = 1048;

/// `Range.selectNode(node)`.
pub(crate) const N_DOM_RANGE_SELECT_NODE: u32 = 1049;

/// `Range.selectNodeContents(node)`.
pub(crate) const N_DOM_RANGE_SELECT_NODE_CONTENTS: u32 = 1050;

/// `Range.comparePoint(node, offset)`.
pub(crate) const N_DOM_RANGE_COMPARE_POINT: u32 = 1051;

/// `Range.compareBoundaryPoints(how, sourceRange)`.
pub(crate) const N_DOM_RANGE_COMPARE_BOUNDARY_POINTS: u32 = 1052;

/// `Range.cloneContents()`.
pub(crate) const N_DOM_RANGE_CLONE_CONTENTS: u32 = 1053;

/// `Range.deleteContents()`.
pub(crate) const N_DOM_RANGE_DELETE_CONTENTS: u32 = 1054;

/// `Range.extractContents()`.
pub(crate) const N_DOM_RANGE_EXTRACT_CONTENTS: u32 = 1055;

/// `Range.createContextualFragment(string)` (DOM Parsing §6 / WHATWG HTML §13.5).
pub(crate) const N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT: u32 = 24_044;

/// `Range.insertNode(node)`.
pub(crate) const N_DOM_RANGE_INSERT_NODE: u32 = 1056;

/// `Range.surroundContents(newParent)`.
pub(crate) const N_DOM_RANGE_SURROUND_CONTENTS: u32 = 1057;

/// `Range.toString()` (the stringifier).
pub(crate) const N_DOM_RANGE_TO_STRING: u32 = 1058;

/// `Range.cloneRange()`.
pub(crate) const N_DOM_RANGE_CLONE_RANGE: u32 = 1059;

/// `Range.detach()`.
pub(crate) const N_DOM_RANGE_DETACH: u32 = 1060;

/// `Range.isPointInRange(node, offset)`.
pub(crate) const N_DOM_RANGE_IS_POINT_IN_RANGE: u32 = 1061;

/// `Range.intersectsNode(node)`.
pub(crate) const N_DOM_RANGE_INTERSECTS_NODE: u32 = 1062;

/// `StaticRange.startContainer`.
pub(crate) const N_DOM_STATIC_RANGE_START_CONTAINER: u32 = 1063;

/// `StaticRange.startOffset`.
pub(crate) const N_DOM_STATIC_RANGE_START_OFFSET: u32 = 1064;

/// `StaticRange.endContainer`.
pub(crate) const N_DOM_STATIC_RANGE_END_CONTAINER: u32 = 1065;

/// `StaticRange.endOffset`.
pub(crate) const N_DOM_STATIC_RANGE_END_OFFSET: u32 = 1066;

/// `StaticRange.collapsed`.
pub(crate) const N_DOM_STATIC_RANGE_COLLAPSED: u32 = 1067;

/// `Document.createTreeWalker(root, whatToShow, filter)`.
pub(crate) const N_DOM_CREATE_TREE_WALKER: u32 = 2000;

/// `TreeWalker.root` getter.
pub(crate) const N_DOM_TREE_WALKER_ROOT: u32 = 2001;

/// `TreeWalker.whatToShow` getter.
pub(crate) const N_DOM_TREE_WALKER_WHAT_TO_SHOW: u32 = 2002;

/// `TreeWalker.filter` getter.
pub(crate) const N_DOM_TREE_WALKER_FILTER: u32 = 2003;

/// `TreeWalker.currentNode` getter.
pub(crate) const N_DOM_TREE_WALKER_CURRENT_NODE: u32 = 2004;

/// `TreeWalker.currentNode` setter.
pub(crate) const N_DOM_TREE_WALKER_CURRENT_NODE_SET: u32 = 2005;

/// `TreeWalker.parentNode()`.
pub(crate) const N_DOM_TREE_WALKER_PARENT_NODE: u32 = 2006;

/// `TreeWalker.firstChild()`.
pub(crate) const N_DOM_TREE_WALKER_FIRST_CHILD: u32 = 2007;

/// `TreeWalker.lastChild()`.
pub(crate) const N_DOM_TREE_WALKER_LAST_CHILD: u32 = 2008;

/// `TreeWalker.previousSibling()`.
pub(crate) const N_DOM_TREE_WALKER_PREVIOUS_SIBLING: u32 = 2009;

/// `TreeWalker.nextSibling()`.
pub(crate) const N_DOM_TREE_WALKER_NEXT_SIBLING: u32 = 2010;

/// `TreeWalker.previousNode()`.
pub(crate) const N_DOM_TREE_WALKER_PREVIOUS_NODE: u32 = 2011;

/// `TreeWalker.nextNode()`.
pub(crate) const N_DOM_TREE_WALKER_NEXT_NODE: u32 = 2012;

/// `URL` constructor (WHATWG URL §6.1.1).
pub(crate) const N_URL: u32 = 2200;

/// `URL.canParse`.
pub(crate) const N_URL_CAN_PARSE: u32 = 2201;

/// `URL.parse`.
pub(crate) const N_URL_PARSE: u32 = 2202;

/// `URL.prototype.toString`.
pub(crate) const N_URL_TO_STRING: u32 = 2203;

/// `URL.prototype.toJSON`.
pub(crate) const N_URL_TO_JSON: u32 = 2204;

/// `get URL.prototype.href`.
pub(crate) const N_URL_HREF: u32 = 2205;

/// `set URL.prototype.href`.
pub(crate) const N_URL_HREF_SET: u32 = 2206;

/// `get URL.prototype.origin`.
pub(crate) const N_URL_ORIGIN: u32 = 2207;

/// `get URL.prototype.protocol`.
pub(crate) const N_URL_PROTOCOL: u32 = 2208;

/// `set URL.prototype.protocol`.
pub(crate) const N_URL_PROTOCOL_SET: u32 = 2209;

/// `get URL.prototype.username`.
pub(crate) const N_URL_USERNAME: u32 = 2210;

/// `set URL.prototype.username`.
pub(crate) const N_URL_USERNAME_SET: u32 = 2211;

/// `get URL.prototype.password`.
pub(crate) const N_URL_PASSWORD: u32 = 2212;

/// `set URL.prototype.password`.
pub(crate) const N_URL_PASSWORD_SET: u32 = 2213;

/// `get URL.prototype.host`.
pub(crate) const N_URL_HOST: u32 = 2214;

/// `set URL.prototype.host`.
pub(crate) const N_URL_HOST_SET: u32 = 2215;

/// `get URL.prototype.hostname`.
pub(crate) const N_URL_HOSTNAME: u32 = 2216;

/// `set URL.prototype.hostname`.
pub(crate) const N_URL_HOSTNAME_SET: u32 = 2217;

/// `get URL.prototype.port`.
pub(crate) const N_URL_PORT: u32 = 2218;

/// `set URL.prototype.port`.
pub(crate) const N_URL_PORT_SET: u32 = 2219;

/// `get URL.prototype.pathname`.
pub(crate) const N_URL_PATHNAME: u32 = 2220;

/// `set URL.prototype.pathname`.
pub(crate) const N_URL_PATHNAME_SET: u32 = 2221;

/// `get URL.prototype.search`.
pub(crate) const N_URL_SEARCH: u32 = 2222;

/// `set URL.prototype.search`.
pub(crate) const N_URL_SEARCH_SET: u32 = 2223;

/// `get URL.prototype.searchParams`.
pub(crate) const N_URL_SEARCH_PARAMS: u32 = 2224;

/// `get URL.prototype.hash`.
pub(crate) const N_URL_HASH: u32 = 2225;

/// `set URL.prototype.hash`.
pub(crate) const N_URL_HASH_SET: u32 = 2226;

/// `URLSearchParams` constructor (WHATWG URL §6.2.1).
pub(crate) const N_URL_SEARCH_PARAMS_CTOR: u32 = 2227;

/// `URLSearchParams.prototype.append`.
pub(crate) const N_URL_PARAMS_APPEND: u32 = 2228;

/// `URLSearchParams.prototype.delete`.
pub(crate) const N_URL_PARAMS_DELETE: u32 = 2229;

/// `URLSearchParams.prototype.get`.
pub(crate) const N_URL_PARAMS_GET: u32 = 2230;

/// `URLSearchParams.prototype.getAll`.
pub(crate) const N_URL_PARAMS_GET_ALL: u32 = 2231;

/// `URLSearchParams.prototype.has`.
pub(crate) const N_URL_PARAMS_HAS: u32 = 2232;

/// `URLSearchParams.prototype.set`.
pub(crate) const N_URL_PARAMS_SET: u32 = 2233;

/// `URLSearchParams.prototype.sort`.
pub(crate) const N_URL_PARAMS_SORT: u32 = 2234;

/// `URLSearchParams.prototype.toString`.
pub(crate) const N_URL_PARAMS_TO_STRING: u32 = 2235;

/// `URLSearchParams.prototype.forEach`.
pub(crate) const N_URL_PARAMS_FOR_EACH: u32 = 2236;

/// `URLSearchParams.prototype.keys`.
pub(crate) const N_URL_PARAMS_KEYS: u32 = 2237;

/// `URLSearchParams.prototype.values`.
pub(crate) const N_URL_PARAMS_VALUES: u32 = 2238;

/// `URLSearchParams.prototype.entries` and `@@iterator`.
pub(crate) const N_URL_PARAMS_ENTRIES: u32 = 2239;

/// `get URLSearchParams.prototype.size`.
pub(crate) const N_URL_PARAMS_SIZE: u32 = 2240;

/// `structuredClone(value[, options])`, WHATWG HTML §2.7.11.
pub(crate) const N_STRUCTURED_CLONE: u32 = 2250;

/// `HTMLElement.click`, WHATWG HTML §6.5.
pub(crate) const N_DOM_CLICK: u32 = 2300;

/// `HTMLElement.focus`, WHATWG HTML §6.6.6.
pub(crate) const N_DOM_FOCUS: u32 = 2301;

/// `HTMLElement.blur`, WHATWG HTML §6.6.6.
pub(crate) const N_DOM_BLUR: u32 = 2302;

/// `Document.activeElement` getter, WHATWG HTML §6.6.6.
pub(crate) const N_DOM_ACTIVE_ELEMENT: u32 = 2303;

/// `Element.attachShadow(init)`, WHATWG DOM §4.8.
pub(crate) const N_DOM_ATTACH_SHADOW: u32 = 2310;

/// `Element.shadowRoot`.
pub(crate) const N_DOM_SHADOW_ROOT: u32 = 2311;

/// `Node.getRootNode(options)`.
pub(crate) const N_DOM_GET_ROOT_NODE: u32 = 2312;

/// `ShadowRoot.host`.
pub(crate) const N_DOM_SHADOW_HOST: u32 = 2313;

/// `ShadowRoot.mode`.
pub(crate) const N_DOM_SHADOW_MODE: u32 = 2314;

/// `ShadowRoot.slotAssignment`.
pub(crate) const N_DOM_SHADOW_SLOT_ASSIGNMENT: u32 = 2315;

/// `ShadowRoot.innerHTML` getter.
pub(crate) const N_DOM_SHADOW_INNER_HTML: u32 = 2316;

/// `ShadowRoot.innerHTML` setter.
pub(crate) const N_DOM_SHADOW_INNER_HTML_SET: u32 = 2317;

/// `Element.slot` getter, reflecting the `slot` content attribute.
pub(crate) const N_DOM_SLOT: u32 = 2318;

/// `Element.slot` setter.
pub(crate) const N_DOM_SLOT_SET: u32 = 2319;

/// `CustomElementRegistry.define`.
pub(crate) const N_CE_DEFINE: u32 = 2320;

/// `CustomElementRegistry.get`.
pub(crate) const N_CE_GET: u32 = 2321;

/// `CustomElementRegistry.whenDefined`.
pub(crate) const N_CE_WHEN_DEFINED: u32 = 2322;

/// `CustomElementRegistry.upgrade`.
pub(crate) const N_CE_UPGRADE: u32 = 2323;

/// Internal executor that parks `whenDefined` resolving functions.
pub(crate) const N_CE_WHEN_DEFINED_EXECUTOR: u32 = 2324;

/// The `HTMLElement` constructor (WHATWG HTML §4.13.3): a registered custom
/// element constructor's `super()` creates or adopts the element.
pub(crate) const N_DOM_HTML_ELEMENT_CTOR: u32 = 2325;

/// CSSOM §6.2.3. `DocumentOrShadowRoot.styleSheets`.
pub(crate) const N_DOM_STYLE_SHEETS: u32 = 2330;
pub(crate) const N_DOM_SHEET_DISABLED: u32 = 2331;
pub(crate) const N_DOM_SHEET_DISABLED_SET: u32 = 2332;
pub(crate) const N_DOM_SHEET_OWNER: u32 = 2333;
pub(crate) const N_DOM_ELEMENT_SHEET: u32 = 2334;

/// WHATWG HTML §4.12.4. `HTMLSlotElement.name`.
pub(crate) const N_DOM_SLOT_NAME: u32 = 2336;
pub(crate) const N_DOM_SLOT_NAME_SET: u32 = 2337;
pub(crate) const N_DOM_SLOT_ASSIGN: u32 = 2338;
pub(crate) const N_DOM_SLOT_ASSIGNED_NODES: u32 = 2339;
pub(crate) const N_DOM_SLOT_ASSIGNED_ELEMENTS: u32 = 2365;

/// `Document.forms`, WHATWG HTML §4.10.4.
pub(crate) const N_DOM_FORMS: u32 = 2400;

/// `HTMLFormElement.elements`, WHATWG HTML §4.10.4.
pub(crate) const N_DOM_FORM_ELEMENTS: u32 = 2401;

/// `HTMLFormElement.length`, WHATWG HTML §4.10.4.
pub(crate) const N_DOM_FORM_LENGTH: u32 = 2402;

/// `HTMLFormElement.submit()`, WHATWG HTML §4.10.21.3.1.
pub(crate) const N_DOM_FORM_SUBMIT: u32 = 2403;

/// `HTMLFormElement.requestSubmit(submitter)`, WHATWG HTML §4.10.21.3.2.
pub(crate) const N_DOM_FORM_REQUEST_SUBMIT: u32 = 2404;

/// `HTMLFormElement.reset()`, WHATWG HTML §4.10.23.
pub(crate) const N_DOM_FORM_RESET: u32 = 2405;

/// `HTMLFormElement.checkValidity()`, WHATWG HTML §4.10.21.3.
pub(crate) const N_DOM_FORM_CHECK_VALIDITY: u32 = 2406;

/// `HTMLFormElement.reportValidity()`, WHATWG HTML §4.10.21.3.
pub(crate) const N_DOM_FORM_REPORT_VALIDITY: u32 = 2407;

/// `HTMLFormControlsCollection.namedItem(name)`, WHATWG HTML §4.10.4.
pub(crate) const N_DOM_FORM_CONTROLS_NAMED_ITEM: u32 = 2408;

/// A form control's reflected `name`, WHATWG HTML §4.10.18.5.
pub(crate) const N_DOM_CONTROL_NAME: u32 = 2409;

/// A form control's reflected `name` setter.
pub(crate) const N_DOM_CONTROL_NAME_SET: u32 = 2410;

/// A form control's reflected `disabled` getter, WHATWG HTML §4.10.18.5.
pub(crate) const N_DOM_CONTROL_DISABLED: u32 = 2411;

/// A form control's reflected `disabled` setter.
pub(crate) const N_DOM_CONTROL_DISABLED_SET: u32 = 2412;

/// A form control's `form` owner, WHATWG HTML §4.10.18.3.
pub(crate) const N_DOM_CONTROL_FORM: u32 = 2413;

/// `HTMLInputElement.value` / `HTMLTextAreaElement.value` / `HTMLButtonElement.value`.
pub(crate) const N_DOM_CONTROL_VALUE: u32 = 2414;

/// The `value` IDL setter of a form control.
pub(crate) const N_DOM_CONTROL_VALUE_SET: u32 = 2415;

/// `HTMLInputElement.checked`.
pub(crate) const N_DOM_INPUT_CHECKED: u32 = 2416;

/// `HTMLInputElement.checked` setter.
pub(crate) const N_DOM_INPUT_CHECKED_SET: u32 = 2417;

/// `HTMLInputElement.type` / `HTMLButtonElement.type` / `HTMLTextAreaElement.type`.
pub(crate) const N_DOM_CONTROL_TYPE: u32 = 2418;

/// `HTMLInputElement.type` / `HTMLButtonElement.type` setter.
pub(crate) const N_DOM_CONTROL_TYPE_SET: u32 = 2419;

/// `HTMLSelectElement.selectedIndex`, WHATWG HTML §4.10.7.
pub(crate) const N_DOM_SELECT_SELECTED_INDEX: u32 = 2420;

/// `HTMLSelectElement.selectedIndex` setter.
pub(crate) const N_DOM_SELECT_SELECTED_INDEX_SET: u32 = 2421;

/// `HTMLSelectElement.options`, WHATWG HTML §4.10.7.
pub(crate) const N_DOM_SELECT_OPTIONS: u32 = 2422;

/// `HTMLSelectElement.length`, WHATWG HTML §4.10.7.
pub(crate) const N_DOM_SELECT_LENGTH: u32 = 2423;

/// `HTMLOptionElement.value`, WHATWG HTML §4.10.10.
pub(crate) const N_DOM_OPTION_VALUE: u32 = 2424;

/// `HTMLOptionElement.value` setter.
pub(crate) const N_DOM_OPTION_VALUE_SET: u32 = 2425;

/// `HTMLOptionElement.text`, WHATWG HTML §4.10.10.
pub(crate) const N_DOM_OPTION_TEXT: u32 = 2426;

/// `HTMLOptionElement.text` setter.
pub(crate) const N_DOM_OPTION_TEXT_SET: u32 = 2427;

/// `HTMLOptionElement.selected`, WHATWG HTML §4.10.10.
pub(crate) const N_DOM_OPTION_SELECTED: u32 = 2428;

/// `HTMLOptionElement.selected` setter.
pub(crate) const N_DOM_OPTION_SELECTED_SET: u32 = 2429;

/// `HTMLOptionElement.index`, WHATWG HTML §4.10.10.
pub(crate) const N_DOM_OPTION_INDEX: u32 = 2430;

/// `new FormData(form?)`, WHATWG XHR §5.1.
pub(crate) const N_FORM_DATA: u32 = 2431;

/// `FormData.append(name, value)`.
pub(crate) const N_FORM_DATA_APPEND: u32 = 2432;

/// `FormData.delete(name)`.
pub(crate) const N_FORM_DATA_DELETE: u32 = 2433;

/// `FormData.get(name)`.
pub(crate) const N_FORM_DATA_GET: u32 = 2434;

/// `FormData.getAll(name)`.
pub(crate) const N_FORM_DATA_GET_ALL: u32 = 2435;

/// `FormData.has(name)`.
pub(crate) const N_FORM_DATA_HAS: u32 = 2436;

/// `FormData.set(name, value)`.
pub(crate) const N_FORM_DATA_SET: u32 = 2437;

/// `FormData.forEach(callback, thisArg)`.
pub(crate) const N_FORM_DATA_FOR_EACH: u32 = 2438;

/// `FormData.prototype.keys` / `values` / `entries` / `@@iterator`.
pub(crate) const N_FORM_DATA_ITERATOR: u32 = 2439;

/// `FormData.prototype.keys`.
pub(crate) const N_FORM_DATA_KEYS: u32 = 2440;

/// `FormData.prototype.values`.
pub(crate) const N_FORM_DATA_VALUES: u32 = 2441;

/// `FormData.prototype.entries`.
pub(crate) const N_FORM_DATA_ENTRIES: u32 = 2442;

/// `Document.getSelection` / `Window.getSelection`.
pub(crate) const N_DOM_GET_SELECTION: u32 = 2500;

/// `Document.elementFromPoint(x, y)`, CSSOM View §5.
pub(crate) const N_DOM_ELEMENT_FROM_POINT: u32 = 3020;

/// `Element.getBoundingClientRect()`, CSSOM View §6.
pub(crate) const N_DOM_GET_BOUNDING_CLIENT_RECT: u32 = 3021;

/// CSSOM View §6 and Geometry Interfaces §4.
pub(crate) const N_DOM_GET_CLIENT_RECTS: u32 = 3022;
pub(crate) const N_DOM_RECT_LIST_LENGTH: u32 = 3023;
pub(crate) const N_DOM_RECT_LIST_ITEM: u32 = 3024;

/// HTML offset metrics, CSSOM View §7.
pub(crate) const N_DOM_OFFSET_PARENT: u32 = 3025;
pub(crate) const N_DOM_OFFSET_LEFT: u32 = 3026;
pub(crate) const N_DOM_OFFSET_TOP: u32 = 3027;
pub(crate) const N_DOM_OFFSET_WIDTH: u32 = 3028;
pub(crate) const N_DOM_OFFSET_HEIGHT: u32 = 3029;

/// `Document.elementsFromPoint(x, y)`, CSSOM View §5.
pub(crate) const N_DOM_ELEMENTS_FROM_POINT: u32 = 3030;

/// `Window.innerWidth`, CSSOM View §4.
pub(crate) const N_WINDOW_INNER_WIDTH: u32 = 3031;

/// `Window.innerHeight`, CSSOM View §4.
pub(crate) const N_WINDOW_INNER_HEIGHT: u32 = 3032;

/// Element client and scroll box metrics, CSSOM View §7.
pub(crate) const N_DOM_CLIENT_TOP: u32 = 4046;
pub(crate) const N_DOM_CLIENT_LEFT: u32 = 4047;
pub(crate) const N_DOM_CLIENT_WIDTH: u32 = 4048;
pub(crate) const N_DOM_CLIENT_HEIGHT: u32 = 4049;
pub(crate) const N_DOM_SCROLL_TOP: u32 = 4050;
pub(crate) const N_DOM_SCROLL_LEFT: u32 = 4051;
pub(crate) const N_DOM_SCROLL_WIDTH: u32 = 4052;
pub(crate) const N_DOM_SCROLL_HEIGHT: u32 = 4053;
pub(crate) const N_DOM_SCROLL_TOP_SET: u32 = 4054;
pub(crate) const N_DOM_SCROLL_LEFT_SET: u32 = 4055;

/// `Window` scroll offsets and scroll methods, CSSOM View §4.
pub(crate) const N_WINDOW_SCROLL_X: u32 = 4076;
pub(crate) const N_WINDOW_SCROLL_Y: u32 = 4077;
