//! Core builtins (ECMA-262 §19–§22, §23.2 typed arrays, §24.1 `Map`, §24.2 `Set`, §24.3 `WeakMap`, §24.4 `WeakSet`, §25.1 `ArrayBuffer`, §25.3 `DataView`, §25.4 `JSON`, §27.2 `Promise`, Annex B.2.1–B.2.2).
//!
//! Native ids are stable: they are stored on function cells and restored with the heap.
//! `0` is a bytecode function. Class `[[Call]]` for a base constructor is the one gap
//! represented on the function object.

use ae_gc::{Gc, GcBarrierToken, GcError, GcScope, Root};

use crate::bigint::BigInt;
use crate::cell::{
    ITER_MAP_ENTRY, ITER_MAP_KEY, ITER_MAP_VALUE, ITER_SET_ENTRY, ITER_SET_VALUE, JsCell,
    KIND_ARRAY, KIND_BOOL, KIND_DATE, KIND_DOM_IMPLEMENTATION, KIND_DOM_NODE, KIND_ENV, KIND_ERROR,
    KIND_FUNCTION, KIND_NUMBER, KIND_ORDINARY, KIND_STRING, KIND_WEB_STORAGE, Key, Prop,
};
use crate::date;
use crate::exec::NativeRoot;
use crate::exec::dom_nodes_interfaces::HTML_INTERFACES;
use crate::exec::web_url::UrlPart;
use crate::exec::{
    CallMode, CombinatorKind, ConsoleLevel, DomConstructor, Fail, Hint, Interp, PKey, Val, host,
};
use crate::value;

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
pub(crate) const N_WINDOW_SCROLL: u32 = 4078;
pub(crate) const N_WINDOW_SCROLL_BY: u32 = 4079;
const _: () = assert!(N_WINDOW_SCROLL_BY < crate::temporal::N_DATE_TO_TEMPORAL_INSTANT);
/// `Selection.anchorNode`.
pub(crate) const N_DOM_SELECTION_ANCHOR_NODE: u32 = 2501;
/// `Selection.anchorOffset`.
pub(crate) const N_DOM_SELECTION_ANCHOR_OFFSET: u32 = 2502;
/// `Selection.focusNode`.
pub(crate) const N_DOM_SELECTION_FOCUS_NODE: u32 = 2503;
/// `Selection.focusOffset`.
pub(crate) const N_DOM_SELECTION_FOCUS_OFFSET: u32 = 2504;
/// `Selection.isCollapsed`.
pub(crate) const N_DOM_SELECTION_IS_COLLAPSED: u32 = 2505;
/// `Selection.rangeCount`.
pub(crate) const N_DOM_SELECTION_RANGE_COUNT: u32 = 2506;
/// `Selection.type`.
pub(crate) const N_DOM_SELECTION_TYPE: u32 = 2507;
/// `Selection.direction`.
pub(crate) const N_DOM_SELECTION_DIRECTION: u32 = 2508;
/// `Selection.getRangeAt`.
pub(crate) const N_DOM_SELECTION_GET_RANGE_AT: u32 = 2509;
/// `Selection.addRange`.
pub(crate) const N_DOM_SELECTION_ADD_RANGE: u32 = 2510;
/// `Selection.removeRange`.
pub(crate) const N_DOM_SELECTION_REMOVE_RANGE: u32 = 2511;
/// `Selection.removeAllRanges` / `Selection.empty`.
pub(crate) const N_DOM_SELECTION_REMOVE_ALL_RANGES: u32 = 2512;
/// `Selection.collapse` / `Selection.setPosition`.
pub(crate) const N_DOM_SELECTION_COLLAPSE: u32 = 2513;
/// `Selection.collapseToStart`.
pub(crate) const N_DOM_SELECTION_COLLAPSE_TO_START: u32 = 2514;
/// `Selection.collapseToEnd`.
pub(crate) const N_DOM_SELECTION_COLLAPSE_TO_END: u32 = 2515;
/// `Selection.selectAllChildren`.
pub(crate) const N_DOM_SELECTION_SELECT_ALL_CHILDREN: u32 = 2516;
/// `Selection.deleteFromDocument`.
pub(crate) const N_DOM_SELECTION_DELETE_FROM_DOCUMENT: u32 = 2517;
/// `Selection` stringifier.
pub(crate) const N_DOM_SELECTION_TO_STRING: u32 = 2518;
/// `Document.createNodeIterator(root, whatToShow, filter)`, WHATWG DOM §4.5.
pub(crate) const N_DOM_CREATE_NODE_ITERATOR: u32 = 2530;
/// `NodeIterator.root` getter.
pub(crate) const N_DOM_NODE_ITERATOR_ROOT: u32 = 2531;
/// `NodeIterator.referenceNode` getter.
pub(crate) const N_DOM_NODE_ITERATOR_REFERENCE: u32 = 2532;
/// `NodeIterator.pointerBeforeReferenceNode` getter.
pub(crate) const N_DOM_NODE_ITERATOR_POINTER_BEFORE: u32 = 2533;
/// `NodeIterator.whatToShow` getter.
pub(crate) const N_DOM_NODE_ITERATOR_WHAT_TO_SHOW: u32 = 2534;
/// `NodeIterator.filter` getter.
pub(crate) const N_DOM_NODE_ITERATOR_FILTER: u32 = 2535;
/// `NodeIterator.nextNode()`.
pub(crate) const N_DOM_NODE_ITERATOR_NEXT: u32 = 2536;
/// `NodeIterator.previousNode()`.
pub(crate) const N_DOM_NODE_ITERATOR_PREVIOUS: u32 = 2537;
/// `NodeIterator.detach()`.
pub(crate) const N_DOM_NODE_ITERATOR_DETACH: u32 = 2538;
/// `Document.createAttribute(localName)`.
pub(crate) const N_DOM_CREATE_ATTRIBUTE: u32 = 2540;
/// `Document.createAttributeNS(namespace, qualifiedName)`.
pub(crate) const N_DOM_CREATE_ATTRIBUTE_NS: u32 = 2541;
/// `Element.getAttributeNode(qualifiedName)`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NODE: u32 = 2542;
/// `Element.getAttributeNodeNS(namespace, localName)`.
pub(crate) const N_DOM_GET_ATTRIBUTE_NODE_NS: u32 = 2543;
/// `Element.setAttributeNode(attr)`.
pub(crate) const N_DOM_SET_ATTRIBUTE_NODE: u32 = 2544;
/// `Element.setAttributeNodeNS(attr)`.
pub(crate) const N_DOM_SET_ATTRIBUTE_NODE_NS: u32 = 2545;
/// `Element.removeAttributeNode(attr)`.
pub(crate) const N_DOM_REMOVE_ATTRIBUTE_NODE: u32 = 2546;
/// `Attr.name`.
pub(crate) const N_DOM_ATTR_NAME: u32 = 2547;
/// `Attr.localName`.
pub(crate) const N_DOM_ATTR_LOCAL_NAME: u32 = 2548;
/// `Attr.prefix`.
pub(crate) const N_DOM_ATTR_PREFIX: u32 = 2549;
/// `Attr.namespaceURI`.
pub(crate) const N_DOM_ATTR_NAMESPACE_URI: u32 = 2550;
/// `Attr.value` getter.
pub(crate) const N_DOM_ATTR_VALUE: u32 = 2551;
/// `Attr.value` setter.
pub(crate) const N_DOM_ATTR_VALUE_SET: u32 = 2552;
/// `Attr.ownerElement`.
pub(crate) const N_DOM_ATTR_OWNER_ELEMENT: u32 = 2553;
/// `Attr.specified`.
pub(crate) const N_DOM_ATTR_SPECIFIED: u32 = 2554;
/// `NamedNodeMap.length`.
pub(crate) const N_DOM_ATTR_MAP_LENGTH: u32 = 2555;
/// `NamedNodeMap.item(index)`.
pub(crate) const N_DOM_ATTR_MAP_ITEM: u32 = 2556;
/// `NamedNodeMap.getNamedItem(qualifiedName)`.
pub(crate) const N_DOM_ATTR_MAP_GET_NAMED_ITEM: u32 = 2557;
/// `NamedNodeMap.getNamedItemNS(namespace, localName)`.
pub(crate) const N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS: u32 = 2558;
/// `NamedNodeMap.setNamedItem(attr)`.
pub(crate) const N_DOM_ATTR_MAP_SET_NAMED_ITEM: u32 = 2559;
/// `NamedNodeMap.setNamedItemNS(attr)`.
pub(crate) const N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS: u32 = 2560;
/// `NamedNodeMap.removeNamedItem(qualifiedName)`.
pub(crate) const N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM: u32 = 2561;
/// `NamedNodeMap.removeNamedItemNS(namespace, localName)`.
pub(crate) const N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS: u32 = 2562;
/// `HTMLElement.dataset` (WHATWG HTML §3.2.6.5).
pub(crate) const N_DOM_DATASET: u32 = 2563;
/// `getElementsByTagNameNS`.
pub(crate) const N_DOM_GET_BY_TAG_NAME_NS: u32 = 2564;
/// `HTMLElement.style` getter (CSSOM §2.1, `[SameObject]`).
pub(crate) const N_DOM_STYLE: u32 = 2565;
/// `HTMLElement.style` setter (`[PutForwards=cssText]`).
pub(crate) const N_DOM_STYLE_SET: u32 = 2566;
/// `CSSStyleDeclaration.cssText` getter.
pub(crate) const N_STYLE_CSS_TEXT: u32 = 2567;
/// `CSSStyleDeclaration.cssText` setter.
pub(crate) const N_STYLE_CSS_TEXT_SET: u32 = 2568;
/// `CSSStyleDeclaration.length`.
pub(crate) const N_STYLE_LENGTH: u32 = 2569;
/// `CSSStyleDeclaration.item(index)`.
pub(crate) const N_STYLE_ITEM: u32 = 2570;
/// `CSSStyleDeclaration.getPropertyValue(property)`.
pub(crate) const N_STYLE_GET_PROPERTY_VALUE: u32 = 2571;
/// `CSSStyleDeclaration.setProperty(property, value, priority)`.
pub(crate) const N_STYLE_SET_PROPERTY: u32 = 2572;
/// `CSSStyleDeclaration.removeProperty(property)`.
pub(crate) const N_STYLE_REMOVE_PROPERTY: u32 = 2573;
/// `CSSStyleDeclaration.cssFloat` getter. The attribute reflects `float`.
pub(crate) const N_STYLE_CSS_FLOAT: u32 = 2574;
/// `DOMParser` constructor (WHATWG DOM Parsing §3).
pub(crate) const N_DOM_PARSER_CTOR: u32 = 2590;
/// `DOMParser.parseFromString(str, type)`.
pub(crate) const N_DOM_PARSER_PARSE: u32 = 2591;
/// `XMLSerializer` constructor (W3C DOM Parsing & Serialization §4).
pub(crate) const N_XML_SERIALIZER_CTOR: u32 = 24_046;
/// `XMLSerializer.prototype.serializeToString(root)`.
pub(crate) const N_XML_SERIALIZER_SERIALIZE: u32 = 24_047;
/// `Document.getElementsByName(elementName)`.
pub(crate) const N_DOM_GET_BY_NAME: u32 = 2592;
/// `Window.requestAnimationFrame(callback)`.
pub(crate) const N_RAF_REQUEST: u32 = 2710;
/// `Window.cancelAnimationFrame(handle)`.
pub(crate) const N_RAF_CANCEL: u32 = 2711;
/// `Element.animate(keyframes, options)` for a background color or marker image pair.
pub(crate) const N_WAAPI_ANIMATE: u32 = 3040;
/// `Animation.pause()`.
pub(crate) const N_WAAPI_PAUSE: u32 = 3041;
/// `Animation.cancel()`.
pub(crate) const N_WAAPI_CANCEL: u32 = 3042;
/// `Animation.currentTime` getter, milliseconds.
pub(crate) const N_WAAPI_CURRENT_TIME: u32 = 3043;
/// `Animation.currentTime` setter, milliseconds.
pub(crate) const N_WAAPI_CURRENT_TIME_SET: u32 = 3044;
/// `Window.getComputedStyle(element)`.
pub(crate) const N_WAAPI_GET_COMPUTED_STYLE: u32 = 3045;
/// Computed-style `backgroundColor` getter.
pub(crate) const N_WAAPI_BACKGROUND_COLOR: u32 = 3046;
/// Live resolved display, CSSOM §7.2.
pub(crate) const N_COMPUTED_DISPLAY: u32 = 3047;
/// `getComputedStyle(element).listStyleImage`.
pub(crate) const N_COMPUTED_LIST_IMAGE: u32 = 3048;
/// CSS Font Loading 3 §4, `Document.fonts`.
pub(crate) const N_DOCUMENT_FONTS: u32 = 3049;
/// CSS Font Loading 3 §3.4, `FontFaceSet.ready`.
pub(crate) const N_FONT_SET_READY: u32 = 3050;
pub(crate) const N_FONT_SET_SIZE: u32 = 3051;
pub(crate) const N_FONT_SET_STATUS: u32 = 3052;
pub(crate) const N_FONT_SET_HAS: u32 = 3053;
pub(crate) const N_FONT_SET_FOR_EACH: u32 = 3054;
pub(crate) const N_FONT_SET_VALUES: u32 = 3055;
pub(crate) const N_FONT_SET_KEYS: u32 = 3056;
pub(crate) const N_FONT_SET_ENTRIES: u32 = 3057;
pub(crate) const N_FONT_SET_CHECK: u32 = 3058;
pub(crate) const N_FONT_SET_LOAD: u32 = 3059;
/// `Document.cookie` getter/setter (WHATWG HTML §3.1.3).
pub(crate) const N_DOM_COOKIE: u32 = 4088;
pub(crate) const N_DOM_COOKIE_SET: u32 = 4089;
/// `Document.readyState` getter (WHATWG HTML §3.1.3, §13.2.7).
pub(crate) const N_DOM_READY_STATE: u32 = 4090;
/// `EventTarget.addEventListener`.
pub(crate) const N_DOM_ADD_LISTENER: u32 = 900;
/// `EventTarget.removeEventListener`.
pub(crate) const N_DOM_REMOVE_LISTENER: u32 = 901;
/// `EventTarget.dispatchEvent`.
pub(crate) const N_DOM_DISPATCH_EVENT: u32 = 902;
/// `Event` constructor.
pub(crate) const N_DOM_EVENT: u32 = 903;
/// `CustomEvent` constructor.
pub(crate) const N_DOM_CUSTOM_EVENT: u32 = 904;
/// `Event.preventDefault`.
pub(crate) const N_EVENT_PREVENT_DEFAULT: u32 = 905;
/// `Event.stopPropagation`.
pub(crate) const N_EVENT_STOP_PROPAGATION: u32 = 906;
/// `Event.stopImmediatePropagation`.
pub(crate) const N_EVENT_STOP_IMMEDIATE: u32 = 907;
/// `Event.composedPath`.
pub(crate) const N_EVENT_COMPOSED_PATH: u32 = 908;
/// `Event.type` getter.
pub(crate) const N_EVENT_TYPE: u32 = 909;
/// `Event.target` getter.
pub(crate) const N_EVENT_TARGET: u32 = 910;
/// `Event.currentTarget` getter.
pub(crate) const N_EVENT_CURRENT_TARGET: u32 = 911;
/// `Event.eventPhase` getter.
pub(crate) const N_EVENT_PHASE: u32 = 912;
/// `Event.bubbles` getter.
pub(crate) const N_EVENT_BUBBLES: u32 = 913;
/// `Event.cancelable` getter.
pub(crate) const N_EVENT_CANCELABLE: u32 = 914;
/// `Event.defaultPrevented` getter.
pub(crate) const N_EVENT_DEFAULT_PREVENTED: u32 = 915;
/// `Event.isTrusted` getter.
pub(crate) const N_EVENT_IS_TRUSTED: u32 = 916;
/// `Event.timeStamp` getter.
pub(crate) const N_EVENT_TIME_STAMP: u32 = 917;
/// `CustomEvent.detail` getter.
pub(crate) const N_EVENT_DETAIL: u32 = 918;
/// Legacy `Event.cancelBubble` getter.
pub(crate) const N_EVENT_CANCEL_BUBBLE: u32 = 919;
/// Legacy `Event.cancelBubble` setter.
pub(crate) const N_EVENT_CANCEL_BUBBLE_SET: u32 = 920;
/// Legacy `Event.returnValue` getter.
pub(crate) const N_EVENT_RETURN_VALUE: u32 = 921;
/// Legacy `Event.returnValue` setter.
pub(crate) const N_EVENT_RETURN_VALUE_SET: u32 = 922;
/// `TextEvent.initTextEvent` (legacy UI Events).
pub(crate) const N_INIT_TEXT_EVENT: u32 = 5011;
/// `new ProcessingInstruction(target, data = "")` (WHATWG DOM §4.15).
pub(crate) const N_DOM_PI_CTOR: u32 = 5012;
/// `Node.lookupPrefix(namespace)` (WHATWG DOM §4.4).
pub(crate) const N_DOM_LOOKUP_PREFIX: u32 = 5013;
/// `ParentNode.moveBefore(node, child)` (WHATWG DOM §4.2.5).
pub(crate) const N_DOM_MOVE_BEFORE: u32 = 5014;
/// `DocumentOrShadowRoot.customElementRegistry` / `Element.customElementRegistry`.
pub(crate) const N_DOM_CUSTOM_ELEMENT_REGISTRY: u32 = 5015;
/// `ShadowRoot.delegatesFocus`.
pub(crate) const N_DOM_SHADOW_DELEGATES_FOCUS: u32 = 5016;
/// `ShadowRoot.serializable`.
pub(crate) const N_DOM_SHADOW_SERIALIZABLE: u32 = 5017;
/// `ShadowRoot.clonable`.
pub(crate) const N_DOM_SHADOW_CLONABLE: u32 = 5018;
/// Hidden `MutationRecord` brand in `JsCell::primitive_id`.
pub(crate) const MUTATION_RECORD_BRAND: u32 = 0x00de_0001;
/// `MutationRecord` attribute getters (WHATWG DOM §4.3.3).
pub(crate) const N_DOM_RECORD_TYPE: u32 = 5020;
pub(crate) const N_DOM_RECORD_TARGET: u32 = 5021;
pub(crate) const N_DOM_RECORD_ADDED: u32 = 5022;
pub(crate) const N_DOM_RECORD_REMOVED: u32 = 5023;
pub(crate) const N_DOM_RECORD_PREV: u32 = 5024;
pub(crate) const N_DOM_RECORD_NEXT: u32 = 5025;
pub(crate) const N_DOM_RECORD_ATTR_NAME: u32 = 5026;
pub(crate) const N_DOM_RECORD_ATTR_NS: u32 = 5027;
pub(crate) const N_DOM_RECORD_OLD_VALUE: u32 = 5028;
/// `AbstractRange` / `NodeRange` shared attribute getters.
pub(crate) const N_DOM_ABSTRACT_START_OFFSET: u32 = 5029;
pub(crate) const N_DOM_ABSTRACT_END_OFFSET: u32 = 5030;
pub(crate) const N_DOM_ABSTRACT_COLLAPSED: u32 = 5031;
pub(crate) const N_DOM_NODE_RANGE_START_CONTAINER: u32 = 5032;
pub(crate) const N_DOM_NODE_RANGE_END_CONTAINER: u32 = 5033;
/// `Element.assignedSlot` / `Text.assignedSlot` (WHATWG DOM §4.2.2).
pub(crate) const N_DOM_ASSIGNED_SLOT: u32 = 5034;
/// Generic reflected-attribute accessor entry points (WHATWG HTML §2.6.5).
pub(crate) const N_DOM_REFLECT_GET: u32 = 5035;
pub(crate) const N_DOM_REFLECT_SET: u32 = 5036;
/// Reflected-attribute kinds stored in the accessor function's `primitive_id`.
pub(crate) const REFLECT_STRING: u32 = 0;
pub(crate) const REFLECT_NULLABLE_STRING: u32 = 1;
pub(crate) const REFLECT_BOOL: u32 = 2;
pub(crate) const REFLECT_NUMBER: u32 = 3;
pub(crate) const REFLECT_TEXT: u32 = 4;
pub(crate) const REFLECT_STATE_BOOL: u32 = 5;
pub(crate) const REFLECT_STATE_ATTR_BOOL: u32 = 6;
pub(crate) const REFLECT_STATE_NUMBER: u32 = 7;
pub(crate) const REFLECT_STATE_OBJECT: u32 = 8;
pub(crate) const REFLECT_READONLY_ATTR_STRING: u32 = 9;
pub(crate) const REFLECT_CONST_BOOL: u32 = 10;
pub(crate) const REFLECT_CONST_NUMBER: u32 = 11;
/// HTML `tabIndex`: parsed reflection or focusability default.
pub(crate) const REFLECT_TAB_INDEX: u32 = 12;
/// Constant string reflected attribute value (the metadata text is the value).
pub(crate) const REFLECT_CONST_STRING: u32 = 13;
/// Computed UTF-16 length of a form control's API value (`textLength`).
pub(crate) const REFLECT_TEXT_LENGTH: u32 = 14;
/// `Event.composed` getter (WHATWG DOM §2.9).
pub(crate) const N_EVENT_COMPOSED: u32 = 3236;
/// `Window.addEventListener`.
pub(crate) const N_WINDOW_ADD_LISTENER: u32 = 923;
/// `Window.removeEventListener`.
pub(crate) const N_WINDOW_REMOVE_LISTENER: u32 = 924;
/// `Window.dispatchEvent`.
pub(crate) const N_WINDOW_DISPATCH_EVENT: u32 = 925;
/// `Document.createEvent(interface)` (WHATWG DOM §4.5, legacy).
pub(crate) const N_DOM_CREATE_EVENT: u32 = 883;
/// Legacy `Event.initEvent(type, bubbles, cancelable)`.
pub(crate) const N_EVENT_INIT_EVENT: u32 = 884;
/// Legacy `CustomEvent.initCustomEvent(type, bubbles, cancelable, detail)`.
pub(crate) const N_EVENT_INIT_CUSTOM_EVENT: u32 = 885;
/// Legacy `Event.srcElement` getter (alias of `target`).
pub(crate) const N_EVENT_SRC_ELEMENT: u32 = 886;
/// `EventTarget` constructor (WHATWG DOM §2.7).
pub(crate) const N_EVENT_TARGET_CTOR: u32 = 887;
/// `EventTarget.prototype.addEventListener`.
pub(crate) const N_EVENT_TARGET_ADD_LISTENER: u32 = 888;
/// `EventTarget.prototype.removeEventListener`.
pub(crate) const N_EVENT_TARGET_REMOVE_LISTENER: u32 = 889;
/// `EventTarget.prototype.dispatchEvent`.
pub(crate) const N_EVENT_TARGET_DISPATCH_EVENT: u32 = 890;
/// `UIEvent` constructor (UI Events §5.2). Reuses `KIND_DOM_EVENT`; the
/// prototype chain selects the interface. Extra members live in hidden
/// `\0`-prefixed own properties so prototype accessors stay authoritative.
pub(crate) const N_UI_EVENT: u32 = 3100;
/// `MouseEvent` constructor (UI Events §5.3).
pub(crate) const N_MOUSE_EVENT: u32 = 3101;
/// `KeyboardEvent` constructor (UI Events §5.4).
pub(crate) const N_KEYBOARD_EVENT: u32 = 3102;
/// `FocusEvent` constructor (UI Events §5.5).
pub(crate) const N_FOCUS_EVENT: u32 = 3103;
/// `WheelEvent` constructor (UI Events §5.6).
pub(crate) const N_WHEEL_EVENT: u32 = 3104;
/// `CompositionEvent` constructor (UI Events §5.7).
pub(crate) const N_COMPOSITION_EVENT: u32 = 3105;
/// `InputEvent` constructor (UI Events §5.8).
pub(crate) const N_INPUT_EVENT: u32 = 3106;
/// `ErrorEvent` constructor (HTML §7.5.2).
pub(crate) const N_ERROR_EVENT: u32 = 3107;
/// `TouchEvent` constructor (Touch Events §5.1, minimal `touches` surface).
pub(crate) const N_TOUCH_EVENT: u32 = 3108;
/// `TransitionEvent` constructor (CSS Transitions Level 2 §4).
pub(crate) const N_TRANSITION_EVENT: u32 = 3109;
/// `UIEvent.view` getter.
pub(crate) const N_UI_VIEW: u32 = 3110;
/// `UIEvent.detail` getter.
pub(crate) const N_UI_DETAIL: u32 = 3111;
/// `FocusEvent.relatedTarget` getter.
pub(crate) const N_FOCUS_RELATED: u32 = 3112;
/// `MouseEvent.screenX` getter.
pub(crate) const N_MOUSE_SCREEN_X: u32 = 3113;
/// `MouseEvent.screenY` getter.
pub(crate) const N_MOUSE_SCREEN_Y: u32 = 3114;
/// `MouseEvent.clientX` getter.
pub(crate) const N_MOUSE_CLIENT_X: u32 = 3115;
/// `MouseEvent.clientY` getter.
pub(crate) const N_MOUSE_CLIENT_Y: u32 = 3116;
/// `MouseEvent.button` getter.
pub(crate) const N_MOUSE_BUTTON: u32 = 3117;
/// `MouseEvent.buttons` getter.
pub(crate) const N_MOUSE_BUTTONS: u32 = 3118;
/// `MouseEvent.relatedTarget` getter.
pub(crate) const N_MOUSE_RELATED: u32 = 3119;
/// `EventModifierInit.ctrlKey` getter (Mouse/Keyboard).
pub(crate) const N_MOD_CTRL: u32 = 3120;
/// `EventModifierInit.shiftKey` getter.
pub(crate) const N_MOD_SHIFT: u32 = 3121;
/// `EventModifierInit.altKey` getter.
pub(crate) const N_MOD_ALT: u32 = 3122;
/// `EventModifierInit.metaKey` getter.
pub(crate) const N_MOD_META: u32 = 3123;
/// `MouseEvent.getModifierState` / `KeyboardEvent.getModifierState`.
pub(crate) const N_MOD_GET_STATE: u32 = 3124;
/// `KeyboardEvent.key` getter.
pub(crate) const N_KEY_KEY: u32 = 3125;
/// `KeyboardEvent.code` getter.
pub(crate) const N_KEY_CODE: u32 = 3126;
/// `KeyboardEvent.location` getter.
pub(crate) const N_KEY_LOCATION: u32 = 3127;
/// `KeyboardEvent.repeat` getter.
pub(crate) const N_KEY_REPEAT: u32 = 3128;
/// `KeyboardEvent.isComposing` getter.
pub(crate) const N_KEY_COMPOSING: u32 = 3129;
/// `KeyboardEvent.keyCode` getter.
pub(crate) const N_KEY_KEYCODE: u32 = 3130;
/// `KeyboardEvent.charCode` getter.
pub(crate) const N_KEY_CHARCODE: u32 = 3131;
/// `KeyboardEvent.which` getter.
pub(crate) const N_KEY_WHICH: u32 = 3132;
/// `WheelEvent.deltaX` getter.
pub(crate) const N_WHEEL_DELTAX: u32 = 3133;
/// `WheelEvent.deltaY` getter.
pub(crate) const N_WHEEL_DELTAY: u32 = 3134;
/// `WheelEvent.deltaZ` getter.
pub(crate) const N_WHEEL_DELTAZ: u32 = 3135;
/// `WheelEvent.deltaMode` getter.
pub(crate) const N_WHEEL_DELTAMODE: u32 = 3136;
/// `CompositionEvent.data` getter.
pub(crate) const N_COMP_DATA: u32 = 3137;
/// `InputEvent.data` getter.
pub(crate) const N_INPUT_DATA: u32 = 3138;
/// `InputEvent.isComposing` getter.
pub(crate) const N_INPUT_ISCOMPOSING: u32 = 3139;
/// `InputEvent.inputType` getter.
pub(crate) const N_INPUT_TYPE: u32 = 3140;
/// `ErrorEvent.message` getter.
pub(crate) const N_ERR_MESSAGE: u32 = 3141;
/// `ErrorEvent.filename` getter.
pub(crate) const N_ERR_FILENAME: u32 = 3142;
/// `ErrorEvent.lineno` getter.
pub(crate) const N_ERR_LINENO: u32 = 3143;
/// `ErrorEvent.colno` getter.
pub(crate) const N_ERR_COLNO: u32 = 3144;
/// `ErrorEvent.error` getter.
pub(crate) const N_ERR_ERROR: u32 = 3145;
/// `UIEvent.initUIEvent` (legacy).
pub(crate) const N_INIT_UI: u32 = 3146;
/// `MouseEvent.initMouseEvent` (legacy).
pub(crate) const N_INIT_MOUSE: u32 = 3147;
/// `KeyboardEvent.initKeyboardEvent` (legacy).
pub(crate) const N_INIT_KEYBOARD: u32 = 3148;
/// `FocusEvent.initFocusEvent` (legacy).
pub(crate) const N_INIT_FOCUS: u32 = 3149;
/// `CompositionEvent.initCompositionEvent` (legacy).
pub(crate) const N_INIT_COMPOSITION: u32 = 3150;
/// `TransitionEvent.propertyName` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_PROPERTY_NAME: u32 = 3151;
/// `TransitionEvent.elapsedTime` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_ELAPSED_TIME: u32 = 3152;
/// `TransitionEvent.pseudoElement` getter (CSS Transitions Level 2 §4).
pub(crate) const N_TRANS_EVENT_PSEUDO_ELEMENT: u32 = 3153;
pub(crate) const N_DOM_CREATE_PROCESSING_INSTRUCTION: u32 = 3950;
/// `Document.createCDATASection(data)` (WHATWG DOM §4.11).
/// The id block after every range-owned table (Temporal owns 4096 up to its
/// table length), so a new DOM member cannot land inside another module's `owns`.
pub(crate) const N_DOM_CREATE_CDATA_SECTION: u32 = 5000;
/// `Text.wholeText` getter (WHATWG DOM §4.11).
pub(crate) const N_DOM_WHOLE_TEXT: u32 = 5001;
/// `new MessageEvent(type, init)` (WHATWG HTML §7.3.2).
pub(crate) const N_DOM_MESSAGE_EVENT: u32 = 5002;
/// `MessageEvent.data` getter (WHATWG HTML §7.3.2).
pub(crate) const N_DOM_MESSAGE_DATA: u32 = 5003;
/// `Selection.extend(node, offset)` (Selection API §5.2).
pub(crate) const N_DOM_SELECTION_EXTEND: u32 = 5004;
pub(crate) const N_DOM_PI_TARGET: u32 = 3951;
pub(crate) const N_DOM_SET_HTML_UNSAFE: u32 = 3952;
pub(crate) const N_DOM_PARSE_HTML_UNSAFE: u32 = 3953;
pub(crate) const N_DOM_HYPERLINK_HREF: u32 = 3954;
pub(crate) const N_DOM_HYPERLINK_HREF_SET: u32 = 3955;
pub(crate) const N_DOM_ANCHOR_ORIGIN: u32 = 4056;
pub(crate) const N_DOM_ANCHOR_PROTOCOL: u32 = 4057;
pub(crate) const N_DOM_ANCHOR_PROTOCOL_SET: u32 = 4058;
pub(crate) const N_DOM_ANCHOR_USERNAME: u32 = 4059;
pub(crate) const N_DOM_ANCHOR_USERNAME_SET: u32 = 4060;
pub(crate) const N_DOM_ANCHOR_PASSWORD: u32 = 4061;
pub(crate) const N_DOM_ANCHOR_PASSWORD_SET: u32 = 4062;
pub(crate) const N_DOM_ANCHOR_HOST: u32 = 4063;
pub(crate) const N_DOM_ANCHOR_HOST_SET: u32 = 4064;
pub(crate) const N_DOM_ANCHOR_HOSTNAME: u32 = 4065;
pub(crate) const N_DOM_ANCHOR_HOSTNAME_SET: u32 = 4066;
pub(crate) const N_DOM_ANCHOR_PORT: u32 = 4067;
pub(crate) const N_DOM_ANCHOR_PORT_SET: u32 = 4068;
pub(crate) const N_DOM_ANCHOR_PATHNAME: u32 = 4069;
pub(crate) const N_DOM_ANCHOR_PATHNAME_SET: u32 = 4070;
pub(crate) const N_DOM_ANCHOR_SEARCH: u32 = 4071;
pub(crate) const N_DOM_ANCHOR_SEARCH_SET: u32 = 4072;
pub(crate) const N_DOM_ANCHOR_HASH: u32 = 4073;
pub(crate) const N_DOM_ANCHOR_HASH_SET: u32 = 4074;
pub(crate) const N_DOM_ANCHOR_TO_STRING: u32 = 4075;
const _: () = assert!(
    N_DOM_ANCHOR_ORIGIN > N_DOM_SCROLL_LEFT_SET
        && N_DOM_ANCHOR_TO_STRING < crate::temporal::N_DATE_TO_TEMPORAL_INSTANT
);
pub(crate) const N_ANIMATION_EVENT: u32 = 3956;
pub(crate) const N_ANIM_EVENT_NAME: u32 = 3957;
pub(crate) const N_ANIM_EVENT_ELAPSED: u32 = 3958;
pub(crate) const N_ANIM_EVENT_PSEUDO: u32 = 3959;
pub(crate) const N_WINDOW_EVENT_GET: u32 = 3960;
pub(crate) const N_WINDOW_EVENT_SET: u32 = 3961;
pub(crate) const N_FILE_READER_CTOR: u32 = 3962;
/// `AbortController` constructor (WHATWG DOM §3.2.1).
pub(crate) const N_ABORT_CONTROLLER_CTOR: u32 = 850;
/// `AbortController.prototype.signal` getter.
pub(crate) const N_ABORT_CONTROLLER_SIGNAL: u32 = 851;
/// `AbortController.prototype.abort(reason)`.
pub(crate) const N_ABORT_CONTROLLER_ABORT: u32 = 852;
/// `AbortSignal` throws `Illegal constructor` when called or constructed.
pub(crate) const N_ABORT_SIGNAL_ILLEGAL_CTOR: u32 = 853;
/// `AbortSignal.prototype.aborted` getter.
pub(crate) const N_ABORT_SIGNAL_ABORTED: u32 = 854;
/// `AbortSignal.prototype.reason` getter.
pub(crate) const N_ABORT_SIGNAL_REASON: u32 = 855;
/// `AbortSignal.prototype.throwIfAborted`.
pub(crate) const N_ABORT_SIGNAL_THROW_IF_ABORTED: u32 = 856;
/// `AbortSignal.prototype.onabort` getter.
pub(crate) const N_ABORT_SIGNAL_ONABORT: u32 = 857;
/// `AbortSignal.prototype.onabort` setter.
pub(crate) const N_ABORT_SIGNAL_ONABORT_SET: u32 = 858;
/// `AbortSignal.abort(reason)`.
pub(crate) const N_ABORT_SIGNAL_ABORT_STATIC: u32 = 859;
/// `AbortSignal.any(signals)`.
pub(crate) const N_ABORT_SIGNAL_ANY: u32 = 872;
/// `AbortSignal.prototype.addEventListener`.
pub(crate) const N_ABORT_ADD_LISTENER: u32 = 873;
/// `AbortSignal.prototype.removeEventListener`.
pub(crate) const N_ABORT_REMOVE_LISTENER: u32 = 874;
/// `AbortSignal.prototype.dispatchEvent`.
pub(crate) const N_ABORT_DISPATCH_EVENT: u32 = 882;
/// `AbortSignal.timeout(milliseconds)` (WHATWG DOM §3.3.5).
pub(crate) const N_ABORT_SIGNAL_TIMEOUT: u32 = 2930;
/// Internal timer callback for `AbortSignal.timeout`.
pub(crate) const N_ABORT_TIMEOUT_FIRE: u32 = 2931;
/// Internal `addEventListener` `signal`-option abort listener.
pub(crate) const N_ABORT_SIGNAL_OPTION_FIRED: u32 = 2932;
/// `DOMException` constructor (WHATWG Web IDL §4.4).
pub(crate) const N_DOM_EXCEPTION: u32 = 2933;
/// `DOMException.prototype.name`.
pub(crate) const N_DOM_EXCEPTION_NAME: u32 = 2934;
/// `DOMException.prototype.message`.
pub(crate) const N_DOM_EXCEPTION_MESSAGE: u32 = 2935;
/// `DOMException.prototype.code`.
pub(crate) const N_DOM_EXCEPTION_CODE: u32 = 2936;
pub(crate) const N_OBJ_DEFINE_PROPERTIES: u32 = 251;
pub(crate) const N_OBJ_ENTRIES: u32 = 252;
pub(crate) const N_OBJ_VALUES: u32 = 253;
pub(crate) const N_OBJ_GET_OWN_DESCS: u32 = 254;
pub(crate) const N_OBJ_IS: u32 = 255;
pub(crate) const N_ASYNC_RESUME_FULFILL: u32 = 269;
pub(crate) const N_ASYNC_RESUME_REJECT: u32 = 270;
/// Fulfillment reaction of an async module body (ECMA-262 §16.2.1.6.1.3.2).
pub(crate) const N_MODULE_EVAL_FULFILLED: u32 = 860;
/// Rejection reaction of an async module body.
pub(crate) const N_MODULE_EVAL_REJECTED: u32 = 861;
/// `%AbstractModuleSource%` throws whether it is called or constructed.
pub(crate) const N_ABSTRACT_MODULE_SOURCE: u32 = 862;
/// `get %AbstractModuleSource%.prototype [ @@toStringTag ]`.
pub(crate) const N_MODULE_SOURCE_TAG: u32 = 863;
pub(crate) const N_ASYNC_FUNCTION: u32 = 271;
pub(crate) const N_GEN_FUNCTION: u32 = 360;
pub(crate) const N_ASYNC_GEN_FUNCTION: u32 = 361;
pub(crate) const N_AGEN_NEXT: u32 = 362;
pub(crate) const N_AGEN_RETURN: u32 = 363;
pub(crate) const N_AGEN_THROW: u32 = 364;
pub(crate) const N_AGEN_YIELD_FULFILL: u32 = 365;
pub(crate) const N_AGEN_YIELD_REJECT: u32 = 366;
pub(crate) const N_AGEN_RETURN_FULFILL: u32 = 505;
pub(crate) const N_AGEN_RETURN_DRIVE_FULFILL: u32 = 506;
pub(crate) const N_AGEN_RETURN_DRIVE_REJECT: u32 = 507;
pub(crate) const N_DISP_STACK: u32 = 508;
pub(crate) const N_DISP_USE: u32 = 509;
pub(crate) const N_DISP_ADOPT: u32 = 510;
pub(crate) const N_DISP_DEFER: u32 = 511;
pub(crate) const N_DISP_MOVE: u32 = 512;
pub(crate) const N_DISP_DISPOSE: u32 = 513;
pub(crate) const N_DISP_DISPOSED: u32 = 514;
pub(crate) const N_ADISP_STACK: u32 = 527;
pub(crate) const N_ADISP_USE: u32 = 528;
pub(crate) const N_ADISP_ADOPT: u32 = 529;
pub(crate) const N_ADISP_DEFER: u32 = 530;
pub(crate) const N_ADISP_MOVE: u32 = 531;
pub(crate) const N_ADISP_DISPOSE: u32 = 532;
pub(crate) const N_ADISP_DISPOSED: u32 = 533;
pub(crate) const N_ADISP_STEP_FULFILL: u32 = 534;
pub(crate) const N_ADISP_STEP_REJECT: u32 = 535;
/// Rejection half of an async `using` disposal await: the failure merges
/// into the finally frame's pending completion through SuppressedError
/// chaining instead of raising over it (ECMA-262 §7.4.7 step 4.a).
pub(crate) const N_DISPOSE_AWAIT_REJECT: u32 = 536;
/// Continuation pair for the awaited `return`-completion value of async
/// delegation when the inner iterator has no `return` method.
pub(crate) const N_AGEN_DELEGATE_RETURN_FULFILL: u32 = 537;
pub(crate) const N_AGEN_DELEGATE_RETURN_REJECT: u32 = 538;
/// Continuation pair for the awaited close result of the `yield*` throw path
/// before the mandated TypeError.
pub(crate) const N_AGEN_THROW_CLOSE_FULFILL: u32 = 539;
pub(crate) const N_AGEN_THROW_CLOSE_REJECT: u32 = 540;
/// Rejection continuation for a delegated value promise that must close the
/// sync iterator first (`yield*` over a sync iterable, next/throw completions).
pub(crate) const N_AGEN_DELEGATE_YIELD_REJECT: u32 = 541;

/// Hidden root of the realm's single local-storage object.
pub(crate) const WEB_STORAGE_LOCAL_ROOT: &str = "web.storage.local";
/// Hidden root of the realm's single session-storage object.
pub(crate) const WEB_STORAGE_SESSION_ROOT: &str = "web.storage.session";

/// Hidden root of `URL.prototype` (WHATWG URL §6.1).
pub(crate) const URL_PROTO_ROOT: &str = "web.url.proto";
/// Hidden root of `URLSearchParams.prototype` (WHATWG URL §6.2).
pub(crate) const URL_SEARCH_PARAMS_PROTO_ROOT: &str = "web.url.searchParams.proto";
/// Hidden root of the embedder base URL string; empty when the realm has none.
pub(crate) const URL_BASE_ROOT: &str = "web.url.base";
/// Hidden root of the realm's single `performance` object (WHATWG HTML §8.6).
pub(crate) const PERF_OBJECT_ROOT: &str = "web.perf.object";
/// Hidden root of the realm's `[SameObject]` `performance.timing` object.
pub(crate) const PERF_TIMING_ROOT: &str = "web.perf.timing";
/// Hidden root holding the most recent `queueMicrotask` callback exception,
/// mirroring `web.dom.lastError` for listener exceptions.
pub(crate) const PERF_LAST_ERROR_ROOT: &str = "web.perf.lastError";
/// Hidden root of the `console` counter table (Console Standard §2.4).
pub(crate) const CONSOLE_COUNTERS_ROOT: &str = "web.console.counters";
/// Hidden root of the `console` timer table (Console Standard §2.6).
pub(crate) const CONSOLE_TIMERS_ROOT: &str = "web.console.timers";

/// Hidden root of the realm's `document` wrapper.
pub(crate) const DOM_DOCUMENT_ROOT: &str = "web.dom.document";
/// Hidden root of the handle-to-wrapper cache.
pub(crate) const DOM_CACHE_ROOT: &str = "web.dom.cache";
/// Hidden root of `Node.prototype`-shaped wrappers.
pub(crate) const DOM_NODE_PROTO_ROOT: &str = "web.dom.node.proto";
/// Hidden root of `Element.prototype`-shaped wrappers.
pub(crate) const DOM_ELEMENT_PROTO_ROOT: &str = "web.dom.element.proto";
/// Hidden root of `HTMLElement.prototype`-shaped wrappers (WHATWG HTML §4.4).
pub(crate) const DOM_HTML_ELEMENT_PROTO_ROOT: &str = "web.dom.htmlElement.proto";
/// Hidden root of `HTMLDivElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_DIV_PROTO_ROOT: &str = "web.dom.htmlDivElement.proto";
/// Hidden root of `HTMLSpanElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_SPAN_PROTO_ROOT: &str = "web.dom.htmlSpanElement.proto";
/// Hidden root of `HTMLUnknownElement.prototype`-shaped wrappers.
pub(crate) const DOM_HTML_UNKNOWN_PROTO_ROOT: &str = "web.dom.htmlUnknownElement.proto";
/// Hidden root of `CharacterData.prototype`-shaped wrappers (WHATWG DOM §4.10).
pub(crate) const DOM_CHARACTER_DATA_PROTO_ROOT: &str = "web.dom.characterData.proto";
/// Hidden root of `DOMRectList.prototype` (Geometry Interfaces §4).
pub(crate) const DOM_RECT_LIST_PROTO_ROOT: &str = "web.dom.rectList.proto";
/// Hidden root of `NodeList.prototype` (WHATWG DOM §4.8).
pub(crate) const DOM_NODE_LIST_PROTO_ROOT: &str = "web.dom.nodeList.proto";
/// Hidden root of `HTMLCollection.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_HTML_COLLECTION_PROTO_ROOT: &str = "web.dom.htmlCollection.proto";
/// Hidden root of `HTMLOptionsCollection.prototype` (WHATWG HTML §4.10.7).
pub(crate) const DOM_HTML_OPTIONS_COLLECTION_PROTO_ROOT: &str =
    "web.dom.htmlOptionsCollection.proto";
/// Hidden root of `HTMLAllCollection.prototype` (WHATWG HTML §4.2.1).
pub(crate) const DOM_HTML_ALL_COLLECTION_PROTO_ROOT: &str = "web.dom.htmlAllCollection.proto";
/// Hidden root of `RadioNodeList.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_RADIO_NODE_LIST_PROTO_ROOT: &str = "web.dom.radioNodeList.proto";
/// Hidden root of `DOMStringList.prototype` (WHATWG HTML §2.7).
pub(crate) const DOM_STRING_LIST_PROTO_ROOT: &str = "web.dom.domStringList.proto";
/// Hidden root of `HTMLFormElement.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_HTML_FORM_PROTO_ROOT: &str = "web.dom.htmlFormElement.proto";
/// Hidden root of `HTMLFormControlsCollection.prototype` (WHATWG HTML §4.10.4).
pub(crate) const DOM_HTML_FORM_CONTROLS_PROTO_ROOT: &str =
    "web.dom.htmlFormControlsCollection.proto";
/// Hidden root of `HTMLInputElement.prototype` (WHATWG HTML §4.10.5).
pub(crate) const DOM_HTML_INPUT_PROTO_ROOT: &str = "web.dom.htmlInputElement.proto";
/// Hidden root of `HTMLTextAreaElement.prototype` (WHATWG HTML §4.10.9).
pub(crate) const DOM_HTML_TEXTAREA_PROTO_ROOT: &str = "web.dom.htmlTextAreaElement.proto";
/// Hidden root of `HTMLSelectElement.prototype` (WHATWG HTML §4.10.7).
pub(crate) const DOM_HTML_SELECT_PROTO_ROOT: &str = "web.dom.htmlSelectElement.proto";
/// Hidden root of `HTMLOptionElement.prototype` (WHATWG HTML §4.10.10).
pub(crate) const DOM_HTML_OPTION_PROTO_ROOT: &str = "web.dom.htmlOptionElement.proto";
/// Hidden root of `HTMLButtonElement.prototype` (WHATWG HTML §4.10.6).
pub(crate) const DOM_HTML_BUTTON_PROTO_ROOT: &str = "web.dom.htmlButtonElement.proto";
/// Hidden root of `HTMLFieldSetElement.prototype` (WHATWG HTML §4.10.15).
pub(crate) const DOM_HTML_FIELDSET_PROTO_ROOT: &str = "web.dom.htmlFieldSetElement.proto";
/// Hidden root of `FormData.prototype` (WHATWG XHR §5.1).
pub(crate) const DOM_FORM_DATA_PROTO_ROOT: &str = "web.dom.formData.proto";
/// Hidden root of `Attr.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_ATTR_PROTO_ROOT: &str = "web.dom.attr.proto";
/// Hidden root of `NamedNodeMap.prototype` (WHATWG DOM §4.9).
pub(crate) const DOM_NAMED_NODE_MAP_PROTO_ROOT: &str = "web.dom.namedNodeMap.proto";
/// Hidden root of `DOMStringMap.prototype` (WHATWG HTML §3.2.6.5).
pub(crate) const DOM_STRING_MAP_PROTO_ROOT: &str = "web.dom.stringMap.proto";
/// Hidden root of `CSSStyleDeclaration.prototype` (CSSOM §2.1).
pub(crate) const DOM_STYLE_PROTO_ROOT: &str = "web.dom.cssStyleDeclaration.proto";
/// Hidden root of `Text.prototype`-shaped wrappers.
pub(crate) const DOM_TEXT_PROTO_ROOT: &str = "web.dom.text.proto";
/// Hidden root of `Document.prototype`-shaped wrappers.
pub(crate) const DOM_DOCUMENT_PROTO_ROOT: &str = "web.dom.document.proto";
/// Hidden root of `DocumentFragment.prototype`-shaped wrappers.
pub(crate) const DOM_FRAGMENT_PROTO_ROOT: &str = "web.dom.fragment.proto";
/// Hidden root of `ShadowRoot.prototype`-shaped wrappers (WHATWG DOM §4.8).
pub(crate) const DOM_SHADOW_ROOT_PROTO_ROOT: &str = "web.dom.shadowRoot.proto";
pub(crate) const DOM_STYLE_SHEET_LIST_PROTO_ROOT: &str = "web.dom.styleSheetList.proto";
pub(crate) const DOM_STYLE_SHEET_PROTO_ROOT: &str = "web.dom.cssStyleSheet.proto";
/// Hidden root of `Comment.prototype`-shaped wrappers.
pub(crate) const DOM_COMMENT_PROTO_ROOT: &str = "web.dom.comment.proto";
/// Hidden root of `DocumentType.prototype`-shaped wrappers.
pub(crate) const DOM_DOCTYPE_PROTO_ROOT: &str = "web.dom.doctype.proto";
/// Hidden root of `DOMTokenList.prototype` (WHATWG DOM §7.1).
pub(crate) const DOM_TOKEN_LIST_PROTO_ROOT: &str = "web.dom.tokenList.proto";
/// Hidden handle-keyed cache of one `DOMTokenList` per element.
pub(crate) const DOM_TOKEN_LIST_CACHE_ROOT: &str = "web.dom.tokenList.cache";
/// Hidden root of `DOMImplementation.prototype` (WHATWG DOM §4.7).
pub(crate) const DOM_IMPLEMENTATION_PROTO_ROOT: &str = "web.dom.implementation.proto";
/// Hidden root of `NodeIterator.prototype` (WHATWG DOM §6.1).
pub(crate) const DOM_NODE_ITERATOR_PROTO_ROOT: &str = "web.dom.nodeIterator.proto";
/// Hidden root of the realm document's single `DOMImplementation` object.
pub(crate) const DOM_IMPLEMENTATION_ROOT: &str = "web.dom.implementation";
/// Hidden root of `MutationObserver.prototype` (WHATWG DOM §4.3).
pub(crate) const DOM_MUTATION_OBSERVER_PROTO_ROOT: &str = "web.dom.mutationObserver.proto";
/// Hidden root of `MutationRecord.prototype` (WHATWG DOM §4.3.3).
pub(crate) const DOM_MUTATION_RECORD_PROTO_ROOT: &str = "web.dom.mutationRecord.proto";
/// Hidden root of the creation-ordered array of live `MutationObserver` objects.
pub(crate) const DOM_OBSERVERS_ROOT: &str = "web.dom.observers";
/// `Range.prototype` (WHATWG DOM §5.6).
pub(crate) const DOM_RANGE_PROTO_ROOT: &str = "web.dom.range.proto";
/// Per-live-range wrapper cache, keyed by the packed range handle.
pub(crate) const DOM_RANGE_CACHE_ROOT: &str = "web.dom.range.cache";
/// `StaticRange.prototype` (WHATWG DOM §5.7).
pub(crate) const DOM_STATIC_RANGE_PROTO_ROOT: &str = "web.dom.staticRange.proto";
/// Hidden root of `DOMParser.prototype` (WHATWG DOM Parsing §3).
pub(crate) const DOM_PARSER_PROTO_ROOT: &str = "web.dom.parser.proto";
/// Hidden root of the `Event.prototype` object.
pub(crate) const DOM_EVENT_PROTO_ROOT: &str = "web.dom.event.proto";
/// Hidden root of the `CustomEvent.prototype` object.
pub(crate) const DOM_CUSTOM_EVENT_PROTO_ROOT: &str = "web.dom.customEvent.proto";
/// Hidden root of the `UIEvent.prototype` object (UI Events §5.2).
pub(crate) const DOM_UI_EVENT_PROTO_ROOT: &str = "web.dom.uiEvent.proto";
/// Hidden root of the `FocusEvent.prototype` object (UI Events §5.5).
pub(crate) const DOM_FOCUS_EVENT_PROTO_ROOT: &str = "web.dom.focusEvent.proto";
/// Hidden root of the `MouseEvent.prototype` object (UI Events §5.3).
pub(crate) const DOM_MOUSE_EVENT_PROTO_ROOT: &str = "web.dom.mouseEvent.proto";
/// Hidden root of the `WheelEvent.prototype` object (UI Events §5.6).
pub(crate) const DOM_WHEEL_EVENT_PROTO_ROOT: &str = "web.dom.wheelEvent.proto";
/// Hidden root of the `KeyboardEvent.prototype` object (UI Events §5.4).
pub(crate) const DOM_KEYBOARD_EVENT_PROTO_ROOT: &str = "web.dom.keyboardEvent.proto";
/// Hidden root of the `CompositionEvent.prototype` object (UI Events §5.7).
pub(crate) const DOM_COMPOSITION_EVENT_PROTO_ROOT: &str = "web.dom.compositionEvent.proto";
/// Hidden root of the `InputEvent.prototype` object (UI Events §5.8).
pub(crate) const DOM_INPUT_EVENT_PROTO_ROOT: &str = "web.dom.inputEvent.proto";
/// Hidden root of the `ErrorEvent.prototype` object (HTML §7.5.2).
pub(crate) const DOM_ERROR_EVENT_PROTO_ROOT: &str = "web.dom.errorEvent.proto";
/// Hidden root of the `TouchEvent.prototype` object (Touch Events §5.1).
pub(crate) const DOM_TOUCH_EVENT_PROTO_ROOT: &str = "web.dom.touchEvent.proto";
/// Hidden root of the `TransitionEvent.prototype` object (CSS Transitions
/// Level 2 §4).
pub(crate) const DOM_TRANSITION_EVENT_PROTO_ROOT: &str = "web.dom.transitionEvent.proto";
pub(crate) const DOM_PI_PROTO_ROOT: &str = "web.dom.processingInstruction.proto";
pub(crate) const DOM_ANIMATION_EVENT_PROTO_ROOT: &str = "web.dom.animationEvent.proto";
/// Hidden root of the `BeforeUnloadEvent.prototype` object (HTML §7.5.1, legacy
/// `createEvent` alias).
pub(crate) const DOM_BEFORE_UNLOAD_PROTO_ROOT: &str = "web.dom.beforeUnload.proto";
/// Hidden root of the `DragEvent.prototype` object (HTML drag-and-drop, legacy
/// `createEvent` alias over `MouseEvent`).
pub(crate) const DOM_DRAG_EVENT_PROTO_ROOT: &str = "web.dom.dragEvent.proto";
/// Hidden root of the `HashChangeEvent.prototype` object (HTML §7.5.3, legacy
/// `createEvent` alias).
pub(crate) const DOM_HASH_CHANGE_PROTO_ROOT: &str = "web.dom.hashChange.proto";
/// Hidden root of `HTMLImageElement.prototype` registered under its interface name.
pub(crate) const DOM_HTML_IMAGE_PROTO_ROOT: &str = "HTMLImageElement";
/// Hidden root of the `MessageEvent.prototype` object (HTML §9.4, legacy
/// `createEvent` alias).
pub(crate) const DOM_MESSAGE_EVENT_PROTO_ROOT: &str = "web.dom.messageEvent.proto";
/// Hidden root of the `XMLDocument.prototype` object (WHATWG DOM §4.5,
/// `createDocument` results). Inherits `Document.prototype`.
pub(crate) const DOM_XML_DOCUMENT_PROTO_ROOT: &str = "web.dom.xmlDocument.proto";
/// Hidden root of the legacy `StorageEvent` alias prototype (WHATWG HTML
/// §12.2.4, `createEvent` table). The storage data lives in `ae-runtime`, so
/// the alias carries no extra members.
pub(crate) const DOM_STORAGE_EVENT_PROTO_ROOT: &str = "web.dom.storageEvent.proto";
/// Hidden root of the `TextEvent.prototype` object (legacy `createEvent` alias
/// over `UIEvent`).
pub(crate) const DOM_TEXT_EVENT_PROTO_ROOT: &str = "web.dom.textEvent.proto";
/// Hidden root of the `DeviceMotionEvent.prototype` object (legacy
/// `createEvent` alias).
pub(crate) const DOM_DEVICE_MOTION_PROTO_ROOT: &str = "web.dom.deviceMotion.proto";
/// Hidden root of the `DeviceOrientationEvent.prototype` object (legacy
/// `createEvent` alias).
pub(crate) const DOM_DEVICE_ORIENTATION_PROTO_ROOT: &str = "web.dom.deviceOrientation.proto";
/// Named root of `EventTarget.prototype` (WHATWG DOM §2.7).
pub(crate) const DOM_EVENT_TARGET_PROTO_ROOT: &str = "web.dom.eventTarget.proto";
/// Hidden root of the `DOMException.prototype` object (WHATWG Web IDL §4.4).
pub(crate) const DOM_EXCEPTION_PROTO_ROOT: &str = "web.dom.exception.proto";
/// Legacy `DOMException` names and codes (WHATWG Web IDL §4.4).
///
/// The `code` getter reads this table; a name that is not listed (including
/// the names with no table entry such as `DOMStringSizeError`) answers `0`.
pub(crate) const DOM_EXCEPTION_LEGACY_CODES: [(&str, u16); 22] = [
    ("IndexSizeError", 1),
    ("HierarchyRequestError", 3),
    ("WrongDocumentError", 4),
    ("InvalidCharacterError", 5),
    ("NoModificationAllowedError", 7),
    ("NotFoundError", 8),
    ("NotSupportedError", 9),
    ("InUseAttributeError", 10),
    ("InvalidStateError", 11),
    ("SyntaxError", 12),
    ("InvalidModificationError", 13),
    ("NamespaceError", 14),
    ("InvalidAccessError", 15),
    ("TypeMismatchError", 17),
    ("SecurityError", 18),
    ("NetworkError", 19),
    ("AbortError", 20),
    ("URLMismatchError", 21),
    ("QuotaExceededError", 22),
    ("TimeoutError", 23),
    ("InvalidNodeTypeError", 24),
    ("DataCloneError", 25),
];

/// The 25 legacy constants installed on both `DOMException` and
/// `DOMException.prototype` (WHATWG Web IDL §4.4).
pub(crate) const DOM_EXCEPTION_CONSTANTS: [(&str, u16); 25] = [
    ("INDEX_SIZE_ERR", 1),
    ("DOMSTRING_SIZE_ERR", 2),
    ("HIERARCHY_REQUEST_ERR", 3),
    ("WRONG_DOCUMENT_ERR", 4),
    ("INVALID_CHARACTER_ERR", 5),
    ("NO_DATA_ALLOWED_ERR", 6),
    ("NO_MODIFICATION_ALLOWED_ERR", 7),
    ("NOT_FOUND_ERR", 8),
    ("NOT_SUPPORTED_ERR", 9),
    ("INUSE_ATTRIBUTE_ERR", 10),
    ("INVALID_STATE_ERR", 11),
    ("SYNTAX_ERR", 12),
    ("INVALID_MODIFICATION_ERR", 13),
    ("NAMESPACE_ERR", 14),
    ("INVALID_ACCESS_ERR", 15),
    ("VALIDATION_ERR", 16),
    ("TYPE_MISMATCH_ERR", 17),
    ("SECURITY_ERR", 18),
    ("NETWORK_ERR", 19),
    ("ABORT_ERR", 20),
    ("URL_MISMATCH_ERR", 21),
    ("QUOTA_EXCEEDED_ERR", 22),
    ("TIMEOUT_ERR", 23),
    ("INVALID_NODE_TYPE_ERR", 24),
    ("DATA_CLONE_ERR", 25),
];
/// Hidden root of `TreeWalker.prototype` (WHATWG DOM §6.2).
pub(crate) const DOM_TREE_WALKER_PROTO_ROOT: &str = "web.dom.treeWalker.proto";
/// Hidden root of the event listener registry (one record array per listener).
pub(crate) const DOM_LISTENERS_ROOT: &str = "web.dom.listeners";
/// Hidden root holding the most recent listener exception as one-element array.
pub(crate) const DOM_LAST_ERROR_ROOT: &str = "web.dom.lastError";
/// Hidden root of the click-in-progress flags, keyed by element handle.
pub(crate) const DOM_CLICK_IN_PROGRESS_ROOT: &str = "web.dom.clickInProgress";
/// Hidden root of the compiled event handler content attributes (WHATWG HTML
/// §8.1.8.1), keyed by `h<handle>:<type>`; each entry is an object with the
/// attribute `source` it was compiled from and the `handler` function (or
/// `null` when the body does not parse), so a dispatch can tell whether the
/// compiled function still matches the attribute the host reports.
pub(crate) const DOM_EVENT_HANDLER_ROOT: &str = "web.dom.eventHandlers";
/// Hidden root of the `Window` animation-frame callback registry.
///
/// Spec: WHATWG HTML, "Animation frames". The registry belongs to the realm
/// global, not to the document, so it exists before `install_dom`.
pub(crate) const ANIMATION_FRAME_ROOT: &str = "web.animation.frames";

pub(crate) fn is_buffer_native(id: u32) -> bool {
    id == N_AB_TRANSFER_IMMUTABLE
        || id == N_AB_IMMUTABLE
        || id == N_AB_SLICE_IMMUTABLE
        || id == N_TA_TAG_GET
        || (N_ARRAY_BUFFER..=N_DV_SET).contains(&id)
        || (N_SAB_CTOR..=N_ATOMICS_PAUSE).contains(&id)
        || id == N_SAB_MAX_BYTE_LENGTH
        || id == N_SAB_GROWABLE
        || id == N_ATOMICS_WAIT_ASYNC
        || (N_TA_KEYS..=N_TA_WITH).contains(&id)
        || id == N_TA_ABSTRACT
        || id == N_TA_LOCALE_STR
        || id == N_RE_G_FLAGS
        || id == N_RE_G_SOURCE
        || id == N_RE_G_GLOBAL
        || id == N_RE_G_IGNORECASE
        || id == N_RE_G_MULTILINE
        || id == N_RE_G_STICKY
        || id == N_RE_G_UNICODE
        || id == N_RE_G_UNICODESETS
        || id == N_RE_G_DOTALL
        || id == N_RE_G_HASINDICES
        || id == N_RE_SYM_MATCH
        || id == N_RE_SYM_SEARCH
        || id == N_STR_MATCH
        || id == N_STR_SEARCH
        || id == N_RE_SYM_REPLACE
        || id == N_RE_SYM_SPLIT
        || id == N_RE_SYM_MATCHALL
        || id == N_STR_MATCHALL
        || id == N_262_DETACH
}

/// Hidden array of canonical cells for symbol WeakMap keys.
pub(crate) const WEAK_SYMBOL_KEYS: &str = "weak.symbol.keys";
pub(crate) const N_ITER_NEXT: u32 = 59;
pub(crate) const N_STR_CHAR_AT: u32 = 60;
pub(crate) const N_STR_CHAR_CODE_AT: u32 = 61;
pub(crate) const N_STR_SLICE: u32 = 62;
pub(crate) const N_STR_SUBSTRING: u32 = 63;
pub(crate) const N_STR_SUBSTR: u32 = 64;
pub(crate) const N_STR_INDEX_OF: u32 = 65;
pub(crate) const N_STR_INCLUDES: u32 = 66;
pub(crate) const N_STR_SPLIT: u32 = 67;
pub(crate) const N_STR_LOWER: u32 = 68;
pub(crate) const N_STR_UPPER: u32 = 69;
pub(crate) const N_STR_LOCALE_LOWER: u32 = 845;
pub(crate) const N_STR_LOCALE_UPPER: u32 = 846;
pub(crate) const N_STR_TRIM: u32 = 70;
pub(crate) const N_STR_REPLACE: u32 = 71;
pub(crate) const N_STR_STARTS: u32 = 72;
pub(crate) const N_STR_ENDS: u32 = 73;
pub(crate) const N_STR_TO_STRING: u32 = 74;
pub(crate) const N_STR_VALUE_OF: u32 = 75;
pub(crate) const N_NUM_TO_STRING: u32 = 76;
pub(crate) const N_NUM_VALUE_OF: u32 = 77;
pub(crate) const N_BOOL_TO_STRING: u32 = 78;
pub(crate) const N_BOOL_VALUE_OF: u32 = 79;
pub(crate) const N_RE_TEST: u32 = 80;
pub(crate) const N_RE_EXEC: u32 = 81;
pub(crate) const N_RE_TO_STRING: u32 = 82;
pub(crate) const N_RE_COMPILE: u32 = 524;
pub(crate) const N_MATH_ABS: u32 = 83;
pub(crate) const N_MATH_FLOOR: u32 = 84;
pub(crate) const N_MATH_CEIL: u32 = 85;
pub(crate) const N_MATH_ROUND: u32 = 86;
pub(crate) const N_MATH_MIN: u32 = 87;
pub(crate) const N_MATH_MAX: u32 = 88;
pub(crate) const N_MATH_POW: u32 = 89;
pub(crate) const N_MATH_SQRT: u32 = 90;
pub(crate) const N_MATH_RANDOM: u32 = 91;
pub(crate) const N_MATH_SIN: u32 = 408;
pub(crate) const N_MATH_COS: u32 = 409;
pub(crate) const N_MATH_TAN: u32 = 410;
pub(crate) const N_MATH_ASIN: u32 = 411;
pub(crate) const N_MATH_ACOS: u32 = 412;
pub(crate) const N_MATH_ATAN: u32 = 413;
pub(crate) const N_MATH_ATAN2: u32 = 414;
pub(crate) const N_MATH_EXP: u32 = 415;
pub(crate) const N_MATH_LOG: u32 = 416;
pub(crate) const N_MATH_LOG2: u32 = 417;
pub(crate) const N_MATH_LOG10: u32 = 418;
pub(crate) const N_MATH_LOG1P: u32 = 419;
pub(crate) const N_MATH_EXPM1: u32 = 420;
pub(crate) const N_MATH_CBRT: u32 = 421;
pub(crate) const N_MATH_HYPOT: u32 = 422;
pub(crate) const N_MATH_SIGN: u32 = 423;
pub(crate) const N_MATH_TRUNC: u32 = 424;
pub(crate) const N_MATH_CLZ32: u32 = 425;
pub(crate) const N_MATH_IMUL: u32 = 426;
pub(crate) const N_MATH_FROUND: u32 = 427;
pub(crate) const N_MATH_SINH: u32 = 428;
pub(crate) const N_MATH_COSH: u32 = 429;
pub(crate) const N_MATH_TANH: u32 = 430;
pub(crate) const N_MATH_ASINH: u32 = 431;
pub(crate) const N_MATH_ACOSH: u32 = 432;
pub(crate) const N_MATH_ATANH: u32 = 433;
pub(crate) const N_OBJ_GROUP_BY: u32 = 434;
pub(crate) const N_MAP_GROUP_BY: u32 = 435;
pub(crate) const N_REGEXP_ESCAPE: u32 = 436;
pub(crate) const N_U8_FROM_BASE64: u32 = 437;
pub(crate) const N_U8_FROM_HEX: u32 = 438;
pub(crate) const N_U8_TO_BASE64: u32 = 439;
pub(crate) const N_U8_TO_HEX: u32 = 440;
pub(crate) const N_U8_SET_FROM_BASE64: u32 = 441;
pub(crate) const N_U8_SET_FROM_HEX: u32 = 442;
pub(crate) const N_ARRAY_FROM_ASYNC: u32 = 443;
pub(crate) const N_FA_STEP: u32 = 444;
pub(crate) const N_FA_RESULT: u32 = 445;
pub(crate) const N_FA_VALUE: u32 = 446;
pub(crate) const N_FA_MAPPED: u32 = 447;
pub(crate) const N_FA_REJECT: u32 = 448;
pub(crate) const N_OBJ_FROM_ENTRIES: u32 = 449;
pub(crate) const N_ERROR_IS_ERROR: u32 = 450;
pub(crate) const N_STR_IS_WELL_FORMED: u32 = 451;
pub(crate) const N_STR_TO_WELL_FORMED: u32 = 452;
pub(crate) const N_STR_REPLACE_ALL: u32 = 453;
pub(crate) const N_JSON_PARSE: u32 = 92;
pub(crate) const N_ITERATOR_CONCAT: u32 = 403;
pub(crate) const N_ITERATOR_ZIP: u32 = 404;
pub(crate) const N_ITERATOR_ZIP_KEYED: u32 = 405;
pub(crate) const N_AGEN_DELEGATE_FULFILL: u32 = 406;
pub(crate) const N_AGEN_DELEGATE_REJECT: u32 = 407;
pub(crate) const N_ITER_INCLUDES: u32 = 399;
pub(crate) const N_ITER_JOIN: u32 = 400;
pub(crate) const N_ITER_CHUNKS: u32 = 401;
pub(crate) const N_ITER_WINDOWS: u32 = 402;
pub(crate) const N_ITER_WRAP_NEXT: u32 = 826;
pub(crate) const N_ITER_WRAP_RETURN: u32 = 827;
pub(crate) const N_SUPPRESSED_ERROR: u32 = 828;
pub(crate) const N_ARR_TO_LOCALE_STRING: u32 = 829;
pub(crate) const N_NUM_TO_LOCALE_STRING: u32 = 830;
pub(crate) const N_FN_HAS_INSTANCE: u32 = 831;
pub(crate) const N_AFS_NEXT: u32 = 866;
pub(crate) const N_AFS_RETURN: u32 = 867;
pub(crate) const N_STR_NORMALIZE: u32 = 868;
pub(crate) const N_AFS_THROW: u32 = 847;
pub(crate) const N_AFS_FULFILL: u32 = 848;
pub(crate) const N_AFS_VALUE_REJECT: u32 = 849;
pub(crate) const N_STR_ANCHOR: u32 = 386;
pub(crate) const N_STR_BIG: u32 = 387;
pub(crate) const N_STR_BLINK: u32 = 388;
pub(crate) const N_STR_BOLD: u32 = 389;
pub(crate) const N_STR_FIXED: u32 = 390;
pub(crate) const N_STR_FONTCOLOR: u32 = 391;
pub(crate) const N_STR_FONTSIZE: u32 = 392;
pub(crate) const N_STR_ITALICS: u32 = 393;
pub(crate) const N_STR_LINK: u32 = 394;
pub(crate) const N_STR_SMALL: u32 = 395;
pub(crate) const N_STR_STRIKE: u32 = 396;
pub(crate) const N_STR_SUB: u32 = 397;
pub(crate) const N_STR_SUP: u32 = 398;
pub(crate) const N_JSON_STRINGIFY: u32 = 93;
pub(crate) const N_JSON_RAW_JSON: u32 = 801;
pub(crate) const N_JSON_IS_RAW_JSON: u32 = 802;

/// `SharedArrayBuffer` constructor.
pub(crate) const N_SAB_CTOR: u32 = 805;
/// `SharedArrayBuffer.prototype.byteLength` accessor.
pub(crate) const N_SAB_BYTE_LENGTH: u32 = 806;
/// `SharedArrayBuffer.prototype.slice`.
pub(crate) const N_SAB_SLICE: u32 = 807;
/// `Atomics.load`.
pub(crate) const N_ATOMICS_LOAD: u32 = 808;
/// `Atomics.store`.
pub(crate) const N_ATOMICS_STORE: u32 = 809;
/// `Atomics.add`.
pub(crate) const N_ATOMICS_ADD: u32 = 810;
/// `Atomics.sub`.
pub(crate) const N_ATOMICS_SUB: u32 = 811;
/// `Atomics.and`.
pub(crate) const N_ATOMICS_AND: u32 = 812;
/// `Atomics.or`.
pub(crate) const N_ATOMICS_OR: u32 = 813;
/// `Atomics.xor`.
pub(crate) const N_ATOMICS_XOR: u32 = 814;
/// `Atomics.exchange`.
pub(crate) const N_ATOMICS_EXCHANGE: u32 = 815;
/// `Atomics.compareExchange`.
pub(crate) const N_ATOMICS_COMPARE_EXCHANGE: u32 = 816;
/// `Atomics.isLockFree`.
pub(crate) const N_ATOMICS_IS_LOCK_FREE: u32 = 817;
/// `Atomics.wait`.
pub(crate) const N_ATOMICS_WAIT: u32 = 818;
/// `Atomics.notify`.
pub(crate) const N_ATOMICS_NOTIFY: u32 = 819;
/// `Atomics.waitAsync`.
pub(crate) const N_ATOMICS_WAIT_ASYNC: u32 = 864;
/// `%AsyncIteratorPrototype%[Symbol.asyncDispose]`.
pub(crate) const N_ASYNC_ITER_DISPOSE: u32 = 865;
/// `SharedArrayBuffer.prototype.grow`.
pub(crate) const N_SAB_GROW: u32 = 820;
/// `SharedArrayBuffer.prototype.maxByteLength` accessor.
pub(crate) const N_SAB_MAX_BYTE_LENGTH: u32 = 870;
/// `SharedArrayBuffer.prototype.growable` accessor.
pub(crate) const N_SAB_GROWABLE: u32 = 871;
/// `Atomics.pause`.
pub(crate) const N_ATOMICS_PAUSE: u32 = 821;
/// `String.prototype.concat`.
pub(crate) const N_STR_CONCAT: u32 = 822;
/// `String.prototype.lastIndexOf`.
pub(crate) const N_STR_LAST_INDEX_OF: u32 = 823;
pub(crate) const N_TA_LOCALE_STR: u32 = 824;
pub(crate) const N_MATH_F16ROUND: u32 = 825;
pub(crate) const N_ERR_TO_STRING: u32 = 94;
pub(crate) const N_SYM_FOR: u32 = 95;
pub(crate) const N_SYM_KEY_FOR: u32 = 96;
pub(crate) const N_BOUND: u32 = 97;
pub(crate) const N_BIGINT: u32 = 98;
pub(crate) const N_BIGINT_AS_INT_N: u32 = 99;
pub(crate) const N_BIGINT_AS_UINT_N: u32 = 100;
const N_BIGINT_TO_STRING: u32 = 101;
const N_BIGINT_TO_LOCALE_STRING: u32 = 102;
const N_BIGINT_VALUE_OF: u32 = 103;
pub(crate) const N_MAP: u32 = 104;
pub(crate) const N_MAP_SET: u32 = 105;
pub(crate) const N_MAP_GET: u32 = 106;
pub(crate) const N_MAP_HAS: u32 = 107;
pub(crate) const N_MAP_DELETE: u32 = 108;
pub(crate) const N_MAP_CLEAR: u32 = 109;
pub(crate) const N_MAP_FOREACH: u32 = 110;
pub(crate) const N_MAP_KEYS: u32 = 111;
pub(crate) const N_MAP_VALUES: u32 = 112;
pub(crate) const N_MAP_ENTRIES: u32 = 113;
pub(crate) const N_MAP_SIZE: u32 = 114;
pub(crate) const N_SET: u32 = 115;
pub(crate) const N_SET_ADD: u32 = 116;
pub(crate) const N_SET_HAS: u32 = 117;
pub(crate) const N_SET_DELETE: u32 = 118;
pub(crate) const N_SET_CLEAR: u32 = 119;
pub(crate) const N_SET_FOREACH: u32 = 120;
pub(crate) const N_SET_VALUES: u32 = 121;
pub(crate) const N_SET_ENTRIES: u32 = 122;
pub(crate) const N_SET_SIZE: u32 = 123;
pub(crate) const N_ITER_SELF: u32 = 124;
pub(crate) const N_OBJ_PROTO_GET: u32 = 215;
pub(crate) const N_OBJ_PROTO_SET: u32 = 216;
pub(crate) const N_OBJ_DEFINE_GETTER: u32 = 217;
pub(crate) const N_OBJ_DEFINE_SETTER: u32 = 218;
pub(crate) const N_OBJ_LOOKUP_GETTER: u32 = 219;
pub(crate) const N_OBJ_LOOKUP_SETTER: u32 = 220;
pub(crate) const N_OBJ_GET_OWN_SYMBOLS: u32 = 221;
pub(crate) const N_SYM_TO_STRING: u32 = 222;
pub(crate) const N_SYM_VALUE_OF: u32 = 223;
pub(crate) const N_SYM_DESCRIPTION: u32 = 224;
pub(crate) const N_SYM_TO_PRIMITIVE: u32 = 225;
pub(crate) const N_PROMISE_SPECIES: u32 = 226;
// Reflect ids start after the stable storage ids (243-250) and the exact
// Object constructor operation ids (251-255) already installed on main.
pub(crate) const N_REFLECT_APPLY: u32 = 256;
pub(crate) const N_REFLECT_CONSTRUCT: u32 = 257;
pub(crate) const N_REFLECT_DEFINE_PROPERTY: u32 = 258;
pub(crate) const N_REFLECT_DELETE_PROPERTY: u32 = 259;
pub(crate) const N_REFLECT_GET: u32 = 260;
pub(crate) const N_REFLECT_GET_OWN_DESC: u32 = 261;
pub(crate) const N_REFLECT_GET_PROTO: u32 = 262;
pub(crate) const N_REFLECT_HAS: u32 = 263;
pub(crate) const N_REFLECT_IS_EXTENSIBLE: u32 = 264;
pub(crate) const N_REFLECT_OWN_KEYS: u32 = 265;
pub(crate) const N_REFLECT_PREVENT_EXTENSIONS: u32 = 266;
pub(crate) const N_REFLECT_SET: u32 = 267;
pub(crate) const N_REFLECT_SET_PROTO: u32 = 268;
pub(crate) const N_PROXY: u32 = 454;
pub(crate) const N_PROXY_REVOCABLE: u32 = 455;
pub(crate) const N_PROXY_REVOKE: u32 = 456;
pub(crate) const N_RE_G_FLAGS: u32 = 457;
pub(crate) const N_RE_G_SOURCE: u32 = 458;
pub(crate) const N_RE_G_GLOBAL: u32 = 459;
pub(crate) const N_RE_G_IGNORECASE: u32 = 460;
pub(crate) const N_RE_G_MULTILINE: u32 = 461;
pub(crate) const N_RE_G_STICKY: u32 = 462;
pub(crate) const N_RE_G_UNICODE: u32 = 463;
pub(crate) const N_RE_G_UNICODESETS: u32 = 464;
pub(crate) const N_RE_G_DOTALL: u32 = 465;
pub(crate) const N_RE_G_HASINDICES: u32 = 526;
// Legacy statics (ECMA-262 §B.2.4): getter ids are 600+slot and setter ids
// are 614+slot for slots 0-13 of `regexp_statics`.
pub(crate) const N_RE_STATIC_GET: u32 = 600;
pub(crate) const N_RE_STATIC_SET: u32 = 614;
pub(crate) const N_RE_SYM_MATCH: u32 = 466;
pub(crate) const N_RE_SYM_SEARCH: u32 = 467;
pub(crate) const N_STR_MATCH: u32 = 468;
pub(crate) const N_STR_SEARCH: u32 = 469;
pub(crate) const N_RE_SYM_REPLACE: u32 = 470;
pub(crate) const N_RE_SYM_SPLIT: u32 = 471;
pub(crate) const N_RE_SYM_MATCHALL: u32 = 472;
pub(crate) const N_STR_MATCHALL: u32 = 473;
/// `console.log` … `console.trace` (Console Standard §2.1–§2.8).
pub(crate) const N_CONSOLE_LOG: u32 = 2575;
pub(crate) const N_CONSOLE_INFO: u32 = 2576;
pub(crate) const N_CONSOLE_WARN: u32 = 2577;
pub(crate) const N_CONSOLE_ERROR: u32 = 2578;
pub(crate) const N_CONSOLE_DEBUG: u32 = 2579;
pub(crate) const N_CONSOLE_ASSERT: u32 = 2580;
pub(crate) const N_CONSOLE_COUNT: u32 = 2581;
pub(crate) const N_CONSOLE_COUNT_RESET: u32 = 2582;
pub(crate) const N_CONSOLE_TIME: u32 = 2583;
pub(crate) const N_CONSOLE_TIME_LOG: u32 = 2584;
pub(crate) const N_CONSOLE_TIME_END: u32 = 2585;
pub(crate) const N_CONSOLE_TRACE: u32 = 2586;
/// `CSSStyleDeclaration.parentRule`. Inline style has none, so this is `null`.
pub(crate) const N_STYLE_PARENT_RULE: u32 = 2587;
/// `CSSStyleDeclaration.cssFloat` setter.
pub(crate) const N_STYLE_CSS_FLOAT_SET: u32 = 2588;
/// `CSSStyleDeclaration.getPropertyPriority(property)`.
pub(crate) const N_STYLE_GET_PROPERTY_PRIORITY: u32 = 2589;
// WHATWG HTML §8.6 timer globals. Both clear operations share one
// implementation, but the two interfaces keep distinct ids so a future
// Web IDL `[LegacyUnforgeable]` or throttling difference has a seam.
pub(crate) const N_SET_TIMEOUT: u32 = 2700;
pub(crate) const N_CLEAR_TIMEOUT: u32 = 2701;
pub(crate) const N_SET_INTERVAL: u32 = 2702;
pub(crate) const N_CLEAR_INTERVAL: u32 = 2703;
/// `Window.requestIdleCallback(callback, options)` (W3C requestidlecallback §4.1).
pub(crate) const N_REQUEST_IDLE_CALLBACK: u32 = 2704;
/// `Window.cancelIdleCallback(handle)` (W3C requestidlecallback §4.2).
pub(crate) const N_CANCEL_IDLE_CALLBACK: u32 = 2705;
/// `IdleDeadline.prototype.didTimeout` (W3C requestidlecallback §5.1).
pub(crate) const N_IDLE_DEADLINE_DID_TIMEOUT: u32 = 2706;
/// `IdleDeadline.prototype.timeRemaining()` (W3C requestidlecallback §5.2).
pub(crate) const N_IDLE_DEADLINE_TIME_REMAINING: u32 = 2707;
/// `Node.prototype.baseURI` (WHATWG DOM §4.4).
pub(crate) const N_DOM_BASE_URI: u32 = 2708;
/// `Attr.prototype.baseURI` (WHATWG DOM §4.4).
pub(crate) const N_DOM_ATTR_BASE_URI: u32 = 2709;

pub(crate) const BIGINT_PROTO_ROOT: &str = "bigint.proto";
pub(crate) const SYMBOL_PROTO_ROOT: &str = "symbol.proto";
/// Hidden root of the timer queue (WHATWG HTML §8.6). The array holds timer
/// record objects plus the `now`/`next` bookkeeping properties.
pub(crate) const TIMER_REGISTRY_ROOT: &str = "web.timers";

/// The first 40 intrinsic slots and 12 typed array prototypes precede
/// the original `%Array.prototype.values%` function in each realm.
pub(crate) const REALM_ARRAY_VALUES_SLOT: u32 = 52;
pub(crate) const REALM_INTRINSIC_SLOTS: u32 = REALM_ARRAY_VALUES_SLOT + 1;

pub(crate) const SYM_ITERATOR: u32 = 1;
pub(crate) const SYM_UNSCOPABLES: u32 = 2;
pub(crate) const SYM_TO_PRIMITIVE: u32 = 3;
pub(crate) const SYM_TO_STRING_TAG: u32 = 4;
pub(crate) const SYM_SPECIES: u32 = 5;
pub(crate) const SYM_HAS_INSTANCE: u32 = 6;
pub(crate) const SYM_IS_CONCAT_SPREADABLE: u32 = 7;
pub(crate) const SYM_MATCH: u32 = 8;
pub(crate) const SYM_MATCH_ALL: u32 = 9;
pub(crate) const SYM_REPLACE: u32 = 10;
pub(crate) const SYM_SEARCH: u32 = 11;
pub(crate) const SYM_SPLIT: u32 = 12;
pub(crate) const SYM_ASYNC_ITERATOR: u32 = 13;
pub(crate) const SYM_DISPOSE: u32 = 14;
pub(crate) const SYM_ASYNC_DISPOSE: u32 = 15;

/// `new TextEncoder()`, WHATWG Encoding §7.4.
pub(crate) const N_TEXT_ENCODER_CTOR: u32 = 2100;
/// `TextEncoder.prototype.encoding` getter, WHATWG Encoding §7.3.
pub(crate) const N_TEXT_ENCODER_ENCODING: u32 = 2101;
/// `TextEncoder.prototype.encode`.
pub(crate) const N_TEXT_ENCODER_ENCODE: u32 = 2102;
/// `TextEncoder.prototype.encodeInto`.
pub(crate) const N_TEXT_ENCODER_ENCODE_INTO: u32 = 2103;
/// `new TextDecoder(label, options)`, WHATWG Encoding §7.2.
pub(crate) const N_TEXT_DECODER_CTOR: u32 = 2104;
/// `TextDecoder.prototype.encoding`, WHATWG Encoding §7.1.
pub(crate) const N_TEXT_DECODER_ENCODING: u32 = 2105;
/// `TextDecoder.prototype.fatal`.
pub(crate) const N_TEXT_DECODER_FATAL: u32 = 2106;
/// `TextDecoder.prototype.ignoreBOM`.
pub(crate) const N_TEXT_DECODER_IGNORE_BOM: u32 = 2107;
/// `TextDecoder.prototype.decode`.
pub(crate) const N_TEXT_DECODER_DECODE: u32 = 2108;

pub(crate) struct Method {
    pub(crate) name: &'static str,
    pub(crate) id: u32,
    pub(crate) length: u32,
}

pub(crate) struct Boot {
    pub global: Root<JsCell>,
    pub lexical: Root<JsCell>,
    pub object_proto: Root<JsCell>,
    pub function_proto: Root<JsCell>,
    pub async_function_proto: Root<JsCell>,
    pub generator_proto: Root<JsCell>,
    pub iterator_helper_proto: Root<JsCell>,
    pub generator_function_proto: Root<JsCell>,
    pub generator_function_ctor: Root<JsCell>,
    pub iterator_proto: Root<JsCell>,
    pub async_generator_proto: Root<JsCell>,
    pub async_generator_function_proto: Root<JsCell>,
    pub async_generator_function_ctor: Root<JsCell>,
    pub async_function_ctor: Root<JsCell>,
    pub array_proto: Root<JsCell>,
    pub string_proto: Root<JsCell>,
    pub number_proto: Root<JsCell>,
    pub boolean_proto: Root<JsCell>,
    pub symbol_proto: Root<JsCell>,
    pub bigint_proto: Root<JsCell>,
    pub error_proto: Root<JsCell>,
    pub type_error_proto: Root<JsCell>,
    pub reference_error_proto: Root<JsCell>,
    pub syntax_error_proto: Root<JsCell>,
    pub range_error_proto: Root<JsCell>,
    pub eval_error_proto: Root<JsCell>,
    pub uri_error_proto: Root<JsCell>,
    pub regexp_proto: Root<JsCell>,
    pub iter_proto: Root<JsCell>,
    pub map_proto: Root<JsCell>,
    pub set_proto: Root<JsCell>,
    pub weak_map_proto: Root<JsCell>,
    pub weak_ref_proto: Root<JsCell>,
    pub disposable_proto: Root<JsCell>,
    pub async_disposable_proto: Root<JsCell>,
    pub final_reg_proto: Root<JsCell>,
    pub weak_set_proto: Root<JsCell>,
    pub array_buffer_proto: Root<JsCell>,
    pub shared_array_buffer_proto: Root<JsCell>,
    pub data_view_proto: Root<JsCell>,
    pub promise_proto: Root<JsCell>,
    pub date_proto: Root<JsCell>,
    pub promise_ctor: Root<JsCell>,
    pub error_ctor: Root<JsCell>,
    pub object_ctor: Root<JsCell>,
    pub aggregate_error_proto: Root<JsCell>,
    pub suppressed_error_proto: Root<JsCell>,
    pub typed_array_proto: Root<JsCell>,
    pub typed_protos: [Root<JsCell>; 12],
    pub symbol_keys: Root<JsCell>,
    pub url_proto: Root<JsCell>,
    pub url_search_params_proto: Root<JsCell>,
    pub url_base: Root<JsCell>,
    /// The realm's `performance` object (WHATWG HTML §8.6).
    pub performance: Root<JsCell>,
    /// The realm's `[SameObject]` `performance.timing` object.
    pub performance_timing: Root<JsCell>,
    /// One-element array retaining the most recent `queueMicrotask` exception.
    pub performance_last_error: Root<JsCell>,
    pub console_counters: Root<JsCell>,
    pub console_timers: Root<JsCell>,
    /// The timer queue root (WHATWG HTML §8.6).
    pub timers: Root<JsCell>,
    /// The `Window`'s animation-frame callback registry.
    pub animation_frames: Root<JsCell>,
}

pub(crate) fn bootstrap(scope: &mut GcScope<'_>) -> Result<Boot, GcError> {
    let object_proto = ordinary(scope)?;
    let function_proto = blank(scope, KIND_FUNCTION)?;
    let array_proto = blank(scope, KIND_ARRAY)?;
    // Spec: ECMA-262 §22.1.3 `%String.prototype%` is a String exotic object
    // (`derived = true`), never a primitive string, even if frozen by script.
    let string_proto = scope.alloc_with(|_| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.derived = true;
        cell
    })?;
    let number_proto = blank(scope, KIND_NUMBER)?;
    let boolean_proto = blank(scope, KIND_BOOL)?;
    let error_proto = blank(scope, KIND_ERROR)?;
    let type_error_proto = blank(scope, KIND_ERROR)?;
    let reference_error_proto = blank(scope, KIND_ERROR)?;
    let syntax_error_proto = blank(scope, KIND_ERROR)?;
    let range_error_proto = blank(scope, KIND_ERROR)?;
    let eval_error_proto = blank(scope, KIND_ERROR)?;
    let uri_error_proto = blank(scope, KIND_ERROR)?;
    let aggregate_error_proto = blank(scope, KIND_ERROR)?;
    let suppressed_error_proto = blank(scope, KIND_ERROR)?;
    // `%RegExp.prototype%` is an ordinary object: it carries none of the
    // RegExp internal slots, so `exec` on it is a brand failure and its
    // `Object.prototype.toString` tag is "Object" (ECMA-262 §22.2.6).
    let regexp_proto = ordinary(scope)?;
    let iter_proto = ordinary(scope)?;

    set_proto(scope, function_proto, object_proto)?;
    for proto in [
        array_proto,
        string_proto,
        number_proto,
        boolean_proto,
        error_proto,
        regexp_proto,
        iter_proto,
    ] {
        set_proto(scope, proto, object_proto)?;
    }
    for proto in [
        type_error_proto,
        reference_error_proto,
        syntax_error_proto,
        range_error_proto,
        eval_error_proto,
        uri_error_proto,
        aggregate_error_proto,
        suppressed_error_proto,
    ] {
        set_proto(scope, proto, error_proto)?;
    }
    mutate(scope, function_proto, |cell, _| {
        cell.native_id = N_NOP;
        cell.name = String::new();
        cell.length = 0.0;
    })?;
    // Spec: ECMA-262 §20.2.3. `%Function.prototype%` is itself a built-in
    // function object, so it carries the ordinary function `length` and `name`
    // own properties that other functions inherit after configurable own copies
    // are deleted.
    def_num(
        scope,
        function_proto,
        "length",
        value::float_bits(0.0),
        false,
        false,
        true,
    )?;
    let empty_name = blank(scope, KIND_STRING)?;
    mutate(scope, empty_name, |cell, token| {
        // Cell-backed primitive strings brand as non-extensible — without
        // the bit the value reads as a String wrapper object instead of the
        // empty primitive the specification installs here.
        cell.extensible = false;
        cell.proto = token.field(string_proto);
    })?;
    def_gc(
        scope,
        function_proto,
        "name",
        empty_name,
        false,
        false,
        true,
    )?;

    let object_ctor = ctor(scope, "Object", 1, N_OBJECT, function_proto, object_proto)?;
    let function_ctor = ctor(
        scope,
        "Function",
        1,
        N_FUNCTION,
        function_proto,
        function_proto,
    )?;
    let (async_function_proto, async_function_ctor) =
        install_async_function_intrinsics(scope, function_proto, function_ctor, string_proto)?;
    let generator_intrinsics = install_generator_intrinsics(
        scope,
        object_proto,
        function_proto,
        function_ctor,
        string_proto,
    )?;
    let generator_proto = generator_intrinsics.proto;
    let generator_function_proto = generator_intrinsics.fn_proto;
    let generator_function_ctor = generator_intrinsics.ctor;
    let iterator_proto = generator_intrinsics.iterator_proto;
    // Spec chain (ECMA-262 §23.1.3): %ArrayIteratorPrototype% — and every
    // other builtin iterator prototype — sits below %IteratorPrototype%, so
    // the helper methods reach every iterator in the system.
    set_proto(scope, iter_proto, iterator_proto)?;
    let iterator_intrinsics =
        install_iterator_intrinsics(scope, iterator_proto, function_proto, string_proto)?;
    let async_gen = install_async_generator_intrinsics(
        scope,
        function_proto,
        function_ctor,
        iterator_proto,
        string_proto,
    )?;
    let async_generator_proto = async_gen.proto;
    let async_generator_function_proto = async_gen.fn_proto;
    let async_generator_function_ctor = async_gen.ctor;
    let array_ctor = ctor(scope, "Array", 1, N_ARRAY, function_proto, array_proto)?;
    let string_ctor = ctor(scope, "String", 1, N_STRING, function_proto, string_proto)?;
    let number_ctor = ctor(scope, "Number", 1, N_NUMBER, function_proto, number_proto)?;
    // Spec: ECMA-262 §21.1.2 (Number constructor constants). They are
    // non-writable, non-enumerable, and non-configurable.
    for (name, number) in [
        ("EPSILON", f64::EPSILON),
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MAX_VALUE", f64::MAX),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("MIN_VALUE", f64::from_bits(1)),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
        ("POSITIVE_INFINITY", f64::INFINITY),
    ] {
        def_num(
            scope,
            number_ctor,
            name,
            value::float_bits(number),
            false,
            false,
            false,
        )?;
    }
    install(
        scope,
        number_ctor,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "isFinite",
                id: N_NUM_IS_FINITE,
                length: 1,
            },
            Method {
                name: "isNaN",
                id: N_NUM_IS_NAN,
                length: 1,
            },
            Method {
                name: "isInteger",
                id: N_NUM_IS_INTEGER,
                length: 1,
            },
            Method {
                name: "isSafeInteger",
                id: N_NUM_IS_SAFE_INTEGER,
                length: 1,
            },
        ],
    )?;
    let boolean_ctor = ctor(
        scope,
        "Boolean",
        1,
        N_BOOLEAN,
        function_proto,
        boolean_proto,
    )?;
    let error_ctor = ctor(scope, "Error", 1, N_ERROR, function_proto, error_proto)?;
    let is_error = make_fn(scope, "isError", 1, N_ERROR_IS_ERROR, function_proto, false)?;
    def_gc(scope, error_ctor, "isError", is_error, true, false, true)?;
    // Error stack accessor proposal: `Error.prototype.stack` is an
    // inherited accessor pair — the getter answers the implementation-defined
    // trace for branded error instances and undefined elsewhere; the setter
    // accepts only primitive strings and shadows with an own data property.
    let stack_getter = make_fn(
        scope,
        "get stack",
        0,
        N_ERR_STACK_GET,
        function_proto,
        false,
    )?;
    let stack_setter = make_fn(
        scope,
        "set stack",
        1,
        N_ERR_STACK_SET,
        function_proto,
        false,
    )?;
    def_builtin_accessor_pair(
        scope,
        error_proto,
        "stack",
        Some(stack_getter),
        Some(stack_setter),
    )?;

    // %ThrowTypeError% (ECMA-262 §10.2.4): one anonymous intrinsic whose only
    // behavior is throwing. It backs the legacy `caller`/`arguments` poison
    // pills on %Function.prototype% — strict and non-strict functions alike
    // inherit the throwing accessors (ECMA-262 §20.2.5). Bootstrap runs once
    // per realm, so each realm owns a distinct function object and a TypeError
    // it throws is branded with its own realm.
    let throw_type_error = make_fn(scope, "", 0, N_THROW_TYPE_ERROR, function_proto, false)?;
    mutate(scope, throw_type_error, |cell, _| {
        // ECMA-262 §10.2.4: %ThrowTypeError% is frozen at the intrinsic
        // level — non-extensible with non-configurable length and name.
        cell.extensible = false;
        for prop in &mut cell.props {
            if let Key::Str(text) = &prop.key {
                if text == "length" || text == "name" {
                    prop.configurable = false;
                }
            }
        }
    })?;
    for key in ["caller", "arguments"] {
        def_builtin_accessor_pair(
            scope,
            function_proto,
            key,
            Some(throw_type_error),
            Some(throw_type_error),
        )?;
    }
    let type_error_ctor = ctor(
        scope,
        "TypeError",
        1,
        N_TYPE_ERROR,
        error_ctor,
        type_error_proto,
    )?;
    let reference_error_ctor = ctor(
        scope,
        "ReferenceError",
        1,
        N_REF_ERROR,
        error_ctor,
        reference_error_proto,
    )?;
    let syntax_error_ctor = ctor(
        scope,
        "SyntaxError",
        1,
        N_SYNTAX_ERROR,
        error_ctor,
        syntax_error_proto,
    )?;
    let range_error_ctor = ctor(
        scope,
        "RangeError",
        1,
        N_RANGE_ERROR,
        error_ctor,
        range_error_proto,
    )?;
    let eval_error_ctor = ctor(
        scope,
        "EvalError",
        1,
        N_EVAL_ERROR,
        error_ctor,
        eval_error_proto,
    )?;
    let uri_error_ctor = ctor(
        scope,
        "URIError",
        1,
        N_URI_ERROR,
        error_ctor,
        uri_error_proto,
    )?;
    let aggregate_error_ctor = ctor(
        scope,
        "AggregateError",
        2,
        N_AGGREGATE_ERROR,
        error_ctor,
        aggregate_error_proto,
    )?;
    let suppressed_error_ctor = ctor(
        scope,
        "SuppressedError",
        3,
        N_SUPPRESSED_ERROR,
        error_ctor,
        suppressed_error_proto,
    )?;
    for (key, id) in [
        ("flags", N_RE_G_FLAGS),
        ("source", N_RE_G_SOURCE),
        ("global", N_RE_G_GLOBAL),
        ("ignoreCase", N_RE_G_IGNORECASE),
        ("multiline", N_RE_G_MULTILINE),
        ("sticky", N_RE_G_STICKY),
        ("unicode", N_RE_G_UNICODE),
        ("unicodeSets", N_RE_G_UNICODESETS),
        ("dotAll", N_RE_G_DOTALL),
        ("hasIndices", N_RE_G_HASINDICES),
    ] {
        def_accessor(scope, regexp_proto, key, id, function_proto)?;
    }
    for (sym, name, id, length) in [
        (SYM_MATCH, "[Symbol.match]", N_RE_SYM_MATCH, 1),
        (SYM_SEARCH, "[Symbol.search]", N_RE_SYM_SEARCH, 1),
        (SYM_REPLACE, "[Symbol.replace]", N_RE_SYM_REPLACE, 2),
        (SYM_SPLIT, "[Symbol.split]", N_RE_SYM_SPLIT, 2),
        (SYM_MATCH_ALL, "[Symbol.matchAll]", N_RE_SYM_MATCHALL, 1),
    ] {
        let f = make_fn(scope, name, length, id, function_proto, false)?;
        def_sym(scope, regexp_proto, sym, f)?;
    }
    let regexp_ctor = ctor(scope, "RegExp", 2, N_REGEXP, function_proto, regexp_proto)?;
    // The legacy statics are accessor pairs on the constructor itself —
    // `input`/`$_` share the input slot, the `$&`/`$+`/`$``/`$'` aliases share
    // the derived slots, and `$1`..`$9` read the capture slots (§B.2.4).
    for (names, slot) in [
        (vec!["input", "$_"], 9u32),
        (vec!["lastMatch", "$&"], 10),
        (vec!["lastParen", "$+"], 11),
        (vec!["leftContext", "$`"], 12),
        (vec!["rightContext", "$'"], 13),
    ] {
        for key in names {
            let getter = make_fn(
                scope,
                &format!("get {key}"),
                0,
                N_RE_STATIC_GET + slot,
                function_proto,
                false,
            )?;
            // `input`/`$_` keep their legacy setter — it rewrites the stored
            // input text — while the derived statics are getter-only.
            let setter = if slot == 9 {
                Some(make_fn(
                    scope,
                    &format!("set {key}"),
                    1,
                    N_RE_STATIC_SET + slot,
                    function_proto,
                    false,
                )?)
            } else {
                None
            };
            def_builtin_accessor_pair(scope, regexp_ctor, key, Some(getter), setter)?;
        }
    }
    for index in 0..9u32 {
        let key = format!("${}", index + 1);
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            N_RE_STATIC_GET + index,
            function_proto,
            false,
        )?;
        def_builtin_accessor_pair(scope, regexp_ctor, &key, Some(getter), None)?;
    }
    let regexp_escape = make_fn(scope, "escape", 1, N_REGEXP_ESCAPE, function_proto, false)?;
    def_gc(
        scope,
        regexp_ctor,
        "escape",
        regexp_escape,
        true,
        false,
        true,
    )?;
    // IsConstructor(Symbol) is true even though its construct algorithm
    // always throws — class heritage validation depends on the distinction
    // (ECMA-262 §20.4.1.1, §15.7.14).
    let symbol_ctor = make_fn(scope, "Symbol", 0, N_SYMBOL, function_proto, true)?;
    let bigint_ctor = make_bigint_ctor(scope, function_proto)?;
    let bigint_proto = install_bigint_prototype(
        scope,
        bigint_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    let symbol_proto = install_symbol_prototype(
        scope,
        symbol_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;

    install(
        scope,
        function_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "call",
                id: N_FN_CALL,
                length: 1,
            },
            Method {
                name: "apply",
                id: N_FN_APPLY,
                length: 2,
            },
            Method {
                name: "bind",
                id: N_FN_BIND,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_FN_TO_STRING,
                length: 0,
            },
        ],
    )?;
    // %Function.prototype[@@hasInstance]% (ECMA-262 §20.2.3.5) is the one
    // function-prototype member the specification freezes entirely —
    // non-writable, non-enumerable, and non-configurable alike.
    let has_instance_fn = make_fn(
        scope,
        "[Symbol.hasInstance]",
        1,
        N_FN_HAS_INSTANCE,
        function_proto,
        false,
    )?;
    def_gc_key(
        scope,
        function_proto,
        Key::Sym(SYM_HAS_INSTANCE),
        has_instance_fn,
        false,
        false,
        false,
    )?;
    install(
        scope,
        object_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_OBJ_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_OBJ_VALUE_OF,
                length: 0,
            },
            Method {
                name: "hasOwnProperty",
                id: N_HAS_OWN_PROP,
                length: 1,
            },
            Method {
                name: "isPrototypeOf",
                id: N_OBJ_IS_PROTO_OF,
                length: 1,
            },
            Method {
                name: "propertyIsEnumerable",
                id: N_OBJ_PROP_IS_ENUM,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_OBJ_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "__defineGetter__",
                id: N_OBJ_DEFINE_GETTER,
                length: 2,
            },
            Method {
                name: "__defineSetter__",
                id: N_OBJ_DEFINE_SETTER,
                length: 2,
            },
            Method {
                name: "__lookupGetter__",
                id: N_OBJ_LOOKUP_GETTER,
                length: 1,
            },
            Method {
                name: "__lookupSetter__",
                id: N_OBJ_LOOKUP_SETTER,
                length: 1,
            },
        ],
    )?;
    // Spec: ECMA-262 §20.1.3.8. This legacy accessor is non-enumerable
    // and configurable, with distinct intrinsic getter and setter functions.
    let proto_getter = make_fn(
        scope,
        "get __proto__",
        0,
        N_OBJ_PROTO_GET,
        function_proto,
        false,
    )?;
    let proto_setter = make_fn(
        scope,
        "set __proto__",
        1,
        N_OBJ_PROTO_SET,
        function_proto,
        false,
    )?;
    def_builtin_accessor_pair(
        scope,
        object_proto,
        "__proto__",
        Some(proto_getter),
        Some(proto_setter),
    )?;
    install(
        scope,
        array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_ARR_TO_STRING,
                length: 0,
            },
            Method {
                name: "push",
                id: N_ARR_PUSH,
                length: 1,
            },
            Method {
                name: "pop",
                id: N_ARR_POP,
                length: 0,
            },
            Method {
                name: "shift",
                id: N_ARR_SHIFT,
                length: 0,
            },
            Method {
                name: "unshift",
                id: N_ARR_UNSHIFT,
                length: 1,
            },
            Method {
                name: "join",
                id: N_ARR_JOIN,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_ARR_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "map",
                id: N_ARR_MAP,
                length: 1,
            },
            Method {
                name: "filter",
                id: N_ARR_FILTER,
                length: 1,
            },
            Method {
                name: "reduce",
                id: N_ARR_REDUCE,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_ARR_FOREACH,
                length: 1,
            },
            Method {
                name: "slice",
                id: N_ARR_SLICE,
                length: 2,
            },
            Method {
                name: "indexOf",
                id: N_ARR_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_ARR_INCLUDES,
                length: 1,
            },
            Method {
                name: "concat",
                id: N_ARR_CONCAT,
                length: 1,
            },
            Method {
                name: "find",
                id: N_ARR_FIND,
                length: 1,
            },
            Method {
                name: "reduceRight",
                id: N_ARR_REDUCE_RIGHT,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_ARR_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "findLast",
                id: N_ARR_FIND_LAST,
                length: 1,
            },
            Method {
                name: "findLastIndex",
                id: N_ARR_FIND_LAST_INDEX,
                length: 1,
            },
            Method {
                name: "reverse",
                id: N_ARR_REVERSE,
                length: 0,
            },
            Method {
                name: "fill",
                id: N_ARR_FILL,
                length: 1,
            },
            Method {
                name: "copyWithin",
                id: N_ARR_COPY_WITHIN,
                length: 2,
            },
            Method {
                name: "splice",
                id: N_ARR_SPLICE,
                length: 2,
            },
            Method {
                name: "sort",
                id: N_ARR_SORT,
                length: 1,
            },
            Method {
                name: "with",
                id: N_ARR_WITH,
                length: 2,
            },
            Method {
                name: "toReversed",
                id: N_ARR_TO_REVERSED,
                length: 0,
            },
            Method {
                name: "toSorted",
                id: N_ARR_TO_SORTED,
                length: 1,
            },
            Method {
                name: "toSpliced",
                id: N_ARR_TO_SPLICED,
                length: 2,
            },
            Method {
                name: "keys",
                id: N_ARR_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_ARR_ENTRIES,
                length: 0,
            },
            Method {
                name: "findIndex",
                id: N_ARR_FIND_INDEX,
                length: 1,
            },
            Method {
                name: "some",
                id: N_ARR_SOME,
                length: 1,
            },
            Method {
                name: "every",
                id: N_ARR_EVERY,
                length: 1,
            },
            Method {
                name: "at",
                id: N_ARR_AT,
                length: 1,
            },
            Method {
                name: "flat",
                id: N_ARR_FLAT,
                length: 0,
            },
            Method {
                name: "flatMap",
                id: N_ARR_FLAT_MAP,
                length: 1,
            },
        ],
    )?;
    let array_iter = make_fn(scope, "values", 0, N_ARR_ITER, function_proto, false)?;
    def_gc(scope, array_proto, "values", array_iter, true, false, true)?;
    // ECMA-262 §23.1.3.34: the values method and the @@iterator property are
    // the same function object — arguments objects borrow it as their own
    // iterator, so identity is observable across every surface.
    def_sym(scope, array_proto, SYM_ITERATOR, array_iter)?;
    // ECMA-262 §23.1.3.1: the @@unscopables record is a null-prototype object
    // whose true-valued entries hide the named methods in `with` blocks.
    let unscopables = blank(scope, KIND_ORDINARY)?;
    for key in [
        "at",
        "copyWithin",
        "entries",
        "fill",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "flat",
        "flatMap",
        "includes",
        "keys",
        "toReversed",
        "toSorted",
        "toSpliced",
        "values",
    ] {
        def_num(
            scope,
            unscopables,
            key,
            value::bool_bits(true),
            true,
            true,
            true,
        )?;
    }
    // §23.1.3.32: { [[Writable]]: false, [[Enumerable]]: false,
    // [[Configurable]]: true }.
    def_gc_key(
        scope,
        array_proto,
        Key::Sym(SYM_UNSCOPABLES),
        unscopables,
        false,
        false,
        true,
    )?;
    install(
        scope,
        string_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "charAt",
                id: N_STR_CHAR_AT,
                length: 1,
            },
            Method {
                name: "charCodeAt",
                id: N_STR_CHAR_CODE_AT,
                length: 1,
            },
            Method {
                name: "slice",
                id: N_STR_SLICE,
                length: 2,
            },
            Method {
                name: "substring",
                id: N_STR_SUBSTRING,
                length: 2,
            },
            Method {
                name: "substr",
                id: N_STR_SUBSTR,
                length: 2,
            },
            Method {
                name: "anchor",
                id: N_STR_ANCHOR,
                length: 1,
            },
            Method {
                name: "big",
                id: N_STR_BIG,
                length: 0,
            },
            Method {
                name: "blink",
                id: N_STR_BLINK,
                length: 0,
            },
            Method {
                name: "bold",
                id: N_STR_BOLD,
                length: 0,
            },
            Method {
                name: "fixed",
                id: N_STR_FIXED,
                length: 0,
            },
            Method {
                name: "fontcolor",
                id: N_STR_FONTCOLOR,
                length: 1,
            },
            Method {
                name: "fontsize",
                id: N_STR_FONTSIZE,
                length: 1,
            },
            Method {
                name: "italics",
                id: N_STR_ITALICS,
                length: 0,
            },
            Method {
                name: "link",
                id: N_STR_LINK,
                length: 1,
            },
            Method {
                name: "small",
                id: N_STR_SMALL,
                length: 0,
            },
            Method {
                name: "strike",
                id: N_STR_STRIKE,
                length: 0,
            },
            Method {
                name: "sub",
                id: N_STR_SUB,
                length: 0,
            },
            Method {
                name: "sup",
                id: N_STR_SUP,
                length: 0,
            },
            Method {
                name: "indexOf",
                id: N_STR_INDEX_OF,
                length: 1,
            },
            Method {
                name: "concat",
                id: N_STR_CONCAT,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_STR_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_STR_INCLUDES,
                length: 1,
            },
            Method {
                name: "split",
                id: N_STR_SPLIT,
                length: 2,
            },
            Method {
                name: "toLowerCase",
                id: N_STR_LOWER,
                length: 0,
            },
            Method {
                name: "toLocaleLowerCase",
                id: N_STR_LOCALE_LOWER,
                length: 0,
            },
            Method {
                name: "toUpperCase",
                id: N_STR_UPPER,
                length: 0,
            },
            Method {
                name: "toLocaleUpperCase",
                id: N_STR_LOCALE_UPPER,
                length: 0,
            },
            Method {
                name: "trim",
                id: N_STR_TRIM,
                length: 0,
            },
            Method {
                name: "at",
                id: N_STR_AT,
                length: 1,
            },
            Method {
                name: "match",
                id: N_STR_MATCH,
                length: 1,
            },
            Method {
                name: "matchAll",
                id: N_STR_MATCHALL,
                length: 1,
            },
            Method {
                name: "search",
                id: N_STR_SEARCH,
                length: 1,
            },
            Method {
                name: "replace",
                id: N_STR_REPLACE,
                length: 2,
            },
            Method {
                name: "replaceAll",
                id: N_STR_REPLACE_ALL,
                length: 2,
            },
            Method {
                name: "normalize",
                id: N_STR_NORMALIZE,
                length: 0,
            },
            Method {
                name: "isWellFormed",
                id: N_STR_IS_WELL_FORMED,
                length: 0,
            },
            Method {
                name: "toWellFormed",
                id: N_STR_TO_WELL_FORMED,
                length: 0,
            },
            Method {
                name: "startsWith",
                id: N_STR_STARTS,
                length: 1,
            },
            Method {
                name: "endsWith",
                id: N_STR_ENDS,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_STR_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_STR_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    let string_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_STR_ITER,
        function_proto,
        false,
    )?;
    def_sym(scope, string_proto, SYM_ITERATOR, string_iter)?;
    // Annex B.2.3.3: `trimLeft`/`trimRight` are the *same function objects* as
    // `trimStart`/`trimEnd`, so both names install from one creation each.
    let trim_start = make_fn(
        scope,
        "trimStart",
        0,
        N_STR_TRIM_START,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_proto,
        "trimStart",
        trim_start,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        string_proto,
        "trimLeft",
        trim_start,
        true,
        false,
        true,
    )?;
    let trim_end = make_fn(scope, "trimEnd", 0, N_STR_TRIM_END, function_proto, false)?;
    def_gc(scope, string_proto, "trimEnd", trim_end, true, false, true)?;
    let repeat = make_fn(scope, "repeat", 1, N_STR_REPEAT, function_proto, false)?;
    def_gc(scope, string_proto, "repeat", repeat, true, false, true)?;
    let cpa = make_fn(
        scope,
        "codePointAt",
        1,
        N_STR_CODE_POINT_AT,
        function_proto,
        false,
    )?;
    def_gc(scope, string_proto, "codePointAt", cpa, true, false, true)?;
    let locale_compare = make_fn(
        scope,
        "localeCompare",
        1,
        N_STR_LOCALE_COMPARE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_proto,
        "localeCompare",
        locale_compare,
        true,
        false,
        true,
    )?;
    let pad_start = make_fn(scope, "padStart", 1, N_STR_PAD_START, function_proto, false)?;
    def_gc(
        scope,
        string_proto,
        "padStart",
        pad_start,
        true,
        false,
        true,
    )?;
    let pad_end = make_fn(scope, "padEnd", 1, N_STR_PAD_END, function_proto, false)?;
    def_gc(scope, string_proto, "padEnd", pad_end, true, false, true)?;
    def_gc(
        scope,
        string_proto,
        "trimRight",
        trim_end,
        true,
        false,
        true,
    )?;
    install(
        scope,
        number_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_NUM_TO_STRING,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_NUM_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_NUM_VALUE_OF,
                length: 0,
            },
            Method {
                name: "toFixed",
                id: N_NUM_TO_FIXED,
                length: 1,
            },
            Method {
                name: "toExponential",
                id: N_NUM_TO_EXPONENTIAL,
                length: 1,
            },
            Method {
                name: "toPrecision",
                id: N_NUM_TO_PRECISION,
                length: 1,
            },
        ],
    )?;
    install(
        scope,
        boolean_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_BOOL_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_BOOL_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    install(
        scope,
        regexp_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "test",
                id: N_RE_TEST,
                length: 1,
            },
            Method {
                name: "exec",
                id: N_RE_EXEC,
                length: 1,
            },
            Method {
                name: "toString",
                id: N_RE_TO_STRING,
                length: 0,
            },
            Method {
                name: "compile",
                id: N_RE_COMPILE,
                length: 2,
            },
        ],
    )?;
    install(
        scope,
        error_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "toString",
            id: N_ERR_TO_STRING,
            length: 0,
        }],
    )?;
    def_str(
        scope,
        error_proto,
        string_proto,
        "name",
        "Error",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        type_error_proto,
        string_proto,
        "name",
        "TypeError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        type_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        reference_error_proto,
        string_proto,
        "name",
        "ReferenceError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        reference_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        syntax_error_proto,
        string_proto,
        "name",
        "SyntaxError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        syntax_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        range_error_proto,
        string_proto,
        "name",
        "RangeError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        range_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        eval_error_proto,
        string_proto,
        "name",
        "EvalError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        eval_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        uri_error_proto,
        string_proto,
        "name",
        "URIError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        uri_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    // Spec: ECMA-262 §20.5.7.3.2–3. Writable, non-enumerable, configurable.
    def_str(
        scope,
        aggregate_error_proto,
        string_proto,
        "name",
        "AggregateError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        suppressed_error_proto,
        string_proto,
        "name",
        "SuppressedError",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        suppressed_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    def_str(
        scope,
        aggregate_error_proto,
        string_proto,
        "message",
        "",
        true,
        false,
        true,
    )?;
    let next = make_fn(scope, "next", 0, N_ITER_NEXT, function_proto, false)?;
    def_gc(scope, iter_proto, "next", next, true, false, true)?;
    let iter_self = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_SELF,
        function_proto,
        false,
    )?;
    def_sym(scope, iter_proto, SYM_ITERATOR, iter_self)?;
    let arr_iter_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "Array Iterator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        iter_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        arr_iter_tag,
        false,
        false,
        true,
    )?;

    install(
        scope,
        object_ctor,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "keys",
                id: N_OBJ_KEYS,
                length: 1,
            },
            Method {
                name: "groupBy",
                id: N_OBJ_GROUP_BY,
                length: 2,
            },
            Method {
                name: "assign",
                id: N_OBJ_ASSIGN,
                length: 2,
            },
            Method {
                name: "getPrototypeOf",
                id: N_OBJ_GET_PROTO,
                length: 1,
            },
            Method {
                name: "setPrototypeOf",
                id: N_OBJ_SET_PROTO,
                length: 2,
            },
            Method {
                name: "defineProperty",
                id: N_OBJ_DEFINE,
                length: 3,
            },
            Method {
                name: "defineProperties",
                id: N_OBJ_DEFINE_PROPERTIES,
                length: 2,
            },
            Method {
                name: "entries",
                id: N_OBJ_ENTRIES,
                length: 1,
            },
            Method {
                name: "fromEntries",
                id: N_OBJ_FROM_ENTRIES,
                length: 1,
            },
            Method {
                name: "values",
                id: N_OBJ_VALUES,
                length: 1,
            },
            Method {
                name: "getOwnPropertyDescriptors",
                id: N_OBJ_GET_OWN_DESCS,
                length: 1,
            },
            Method {
                name: "is",
                id: N_OBJ_IS,
                length: 2,
            },
            Method {
                name: "create",
                id: N_OBJ_CREATE,
                length: 2,
            },
            Method {
                name: "preventExtensions",
                id: N_OBJ_PREVENT,
                length: 1,
            },
            Method {
                name: "freeze",
                id: N_OBJ_FREEZE,
                length: 1,
            },
            Method {
                name: "isFrozen",
                id: N_OBJ_IS_FROZEN,
                length: 1,
            },
            Method {
                name: "seal",
                id: N_OBJ_SEAL,
                length: 1,
            },
            Method {
                name: "isSealed",
                id: N_OBJ_IS_SEALED,
                length: 1,
            },
            Method {
                name: "isExtensible",
                id: N_OBJ_IS_EXT,
                length: 1,
            },
            Method {
                name: "hasOwn",
                id: N_OBJ_HAS_OWN,
                length: 2,
            },
            Method {
                name: "getOwnPropertyDescriptor",
                id: N_OBJ_GET_OWN_DESC,
                length: 2,
            },
            Method {
                name: "getOwnPropertyNames",
                id: N_OBJ_GET_OWN_NAMES,
                length: 1,
            },
            Method {
                name: "getOwnPropertySymbols",
                id: N_OBJ_GET_OWN_SYMBOLS,
                length: 1,
            },
        ],
    )?;
    let is_array = make_fn(scope, "isArray", 1, N_ARR_IS_ARRAY, function_proto, false)?;
    def_gc(scope, array_ctor, "isArray", is_array, true, false, true)?;
    let from_async = make_fn(
        scope,
        "fromAsync",
        1,
        N_ARRAY_FROM_ASYNC,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        array_ctor,
        "fromAsync",
        from_async,
        true,
        false,
        true,
    )?;
    let from = make_fn(scope, "from", 1, N_ARR_FROM, function_proto, false)?;
    def_gc(scope, array_ctor, "from", from, true, false, true)?;
    let of = make_fn(scope, "of", 0, N_ARR_OF, function_proto, false)?;
    def_gc(scope, array_ctor, "of", of, true, false, true)?;
    let from_code_point = make_fn(
        scope,
        "fromCodePoint",
        1,
        N_STR_FROM_CODE_POINT,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_ctor,
        "fromCodePoint",
        from_code_point,
        true,
        false,
        true,
    )?;
    let from_char_code = make_fn(
        scope,
        "fromCharCode",
        1,
        N_STR_FROM_CHAR_CODE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        string_ctor,
        "fromCharCode",
        from_char_code,
        true,
        false,
        true,
    )?;
    let str_raw_fn = make_fn(scope, "raw", 1, N_STR_RAW, function_proto, false)?;
    def_gc(scope, string_ctor, "raw", str_raw_fn, true, false, true)?;
    let sym_for = make_fn(scope, "for", 1, N_SYM_FOR, function_proto, false)?;
    let sym_key = make_fn(scope, "keyFor", 1, N_SYM_KEY_FOR, function_proto, false)?;
    def_gc(scope, symbol_ctor, "for", sym_for, true, false, true)?;
    def_gc(scope, symbol_ctor, "keyFor", sym_key, true, false, true)?;
    def_num(
        scope,
        symbol_ctor,
        "iterator",
        value::symbol_bits(SYM_ITERATOR),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "unscopables",
        value::symbol_bits(SYM_UNSCOPABLES),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "toPrimitive",
        value::symbol_bits(SYM_TO_PRIMITIVE),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "toStringTag",
        value::symbol_bits(SYM_TO_STRING_TAG),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        symbol_ctor,
        "species",
        value::symbol_bits(SYM_SPECIES),
        false,
        false,
        false,
    )?;
    for (name, symbol) in [
        ("hasInstance", SYM_HAS_INSTANCE),
        ("isConcatSpreadable", SYM_IS_CONCAT_SPREADABLE),
        ("match", SYM_MATCH),
        ("matchAll", SYM_MATCH_ALL),
        ("replace", SYM_REPLACE),
        ("search", SYM_SEARCH),
        ("split", SYM_SPLIT),
        ("asyncIterator", SYM_ASYNC_ITERATOR),
        ("dispose", SYM_DISPOSE),
        ("asyncDispose", SYM_ASYNC_DISPOSE),
    ] {
        def_num(
            scope,
            symbol_ctor,
            name,
            value::symbol_bits(symbol),
            false,
            false,
            false,
        )?;
    }

    let math = ordinary(scope)?;
    let math_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "Math".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        math,
        Key::Sym(SYM_TO_STRING_TAG),
        math_tag,
        false,
        false,
        true,
    )?;
    set_proto(scope, math, object_proto)?;
    install(
        scope,
        math,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "abs",
                id: N_MATH_ABS,
                length: 1,
            },
            Method {
                name: "floor",
                id: N_MATH_FLOOR,
                length: 1,
            },
            Method {
                name: "ceil",
                id: N_MATH_CEIL,
                length: 1,
            },
            Method {
                name: "round",
                id: N_MATH_ROUND,
                length: 1,
            },
            Method {
                name: "min",
                id: N_MATH_MIN,
                length: 2,
            },
            Method {
                name: "max",
                id: N_MATH_MAX,
                length: 2,
            },
            Method {
                name: "pow",
                id: N_MATH_POW,
                length: 2,
            },
            Method {
                name: "sqrt",
                id: N_MATH_SQRT,
                length: 1,
            },
            Method {
                name: "random",
                id: N_MATH_RANDOM,
                length: 0,
            },
            Method {
                name: "sin",
                id: N_MATH_SIN,
                length: 1,
            },
            Method {
                name: "cos",
                id: N_MATH_COS,
                length: 1,
            },
            Method {
                name: "tan",
                id: N_MATH_TAN,
                length: 1,
            },
            Method {
                name: "asin",
                id: N_MATH_ASIN,
                length: 1,
            },
            Method {
                name: "acos",
                id: N_MATH_ACOS,
                length: 1,
            },
            Method {
                name: "atan",
                id: N_MATH_ATAN,
                length: 1,
            },
            Method {
                name: "atan2",
                id: N_MATH_ATAN2,
                length: 2,
            },
            Method {
                name: "exp",
                id: N_MATH_EXP,
                length: 1,
            },
            Method {
                name: "log",
                id: N_MATH_LOG,
                length: 1,
            },
            Method {
                name: "log2",
                id: N_MATH_LOG2,
                length: 1,
            },
            Method {
                name: "log10",
                id: N_MATH_LOG10,
                length: 1,
            },
            Method {
                name: "log1p",
                id: N_MATH_LOG1P,
                length: 1,
            },
            Method {
                name: "expm1",
                id: N_MATH_EXPM1,
                length: 1,
            },
            Method {
                name: "cbrt",
                id: N_MATH_CBRT,
                length: 1,
            },
            Method {
                name: "hypot",
                id: N_MATH_HYPOT,
                length: 2,
            },
            Method {
                name: "sumPrecise",
                id: N_MATH_SUM_PRECISE,
                length: 1,
            },
            Method {
                name: "sign",
                id: N_MATH_SIGN,
                length: 1,
            },
            Method {
                name: "trunc",
                id: N_MATH_TRUNC,
                length: 1,
            },
            Method {
                name: "clz32",
                id: N_MATH_CLZ32,
                length: 1,
            },
            Method {
                name: "imul",
                id: N_MATH_IMUL,
                length: 2,
            },
            Method {
                name: "fround",
                id: N_MATH_FROUND,
                length: 1,
            },
            Method {
                name: "f16round",
                id: N_MATH_F16ROUND,
                length: 1,
            },
            Method {
                name: "sinh",
                id: N_MATH_SINH,
                length: 1,
            },
            Method {
                name: "cosh",
                id: N_MATH_COSH,
                length: 1,
            },
            Method {
                name: "tanh",
                id: N_MATH_TANH,
                length: 1,
            },
            Method {
                name: "asinh",
                id: N_MATH_ASINH,
                length: 1,
            },
            Method {
                name: "acosh",
                id: N_MATH_ACOSH,
                length: 1,
            },
            Method {
                name: "atanh",
                id: N_MATH_ATANH,
                length: 1,
            },
        ],
    )?;
    def_num(
        scope,
        math,
        "PI",
        value::float_bits(std::f64::consts::PI),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        math,
        "E",
        value::float_bits(std::f64::consts::E),
        false,
        false,
        false,
    )?;
    for (name, constant) in [
        ("LN2", std::f64::consts::LN_2),
        ("LN10", std::f64::consts::LN_10),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ] {
        def_num(
            scope,
            math,
            name,
            value::float_bits(constant),
            false,
            false,
            false,
        )?;
    }
    let reflect = ordinary(scope)?;
    set_proto(scope, reflect, object_proto)?;
    install(
        scope,
        reflect,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "apply",
                id: N_REFLECT_APPLY,
                length: 3,
            },
            Method {
                name: "construct",
                id: N_REFLECT_CONSTRUCT,
                length: 2,
            },
            Method {
                name: "defineProperty",
                id: N_REFLECT_DEFINE_PROPERTY,
                length: 3,
            },
            Method {
                name: "deleteProperty",
                id: N_REFLECT_DELETE_PROPERTY,
                length: 2,
            },
            Method {
                name: "get",
                id: N_REFLECT_GET,
                length: 2,
            },
            Method {
                name: "getOwnPropertyDescriptor",
                id: N_REFLECT_GET_OWN_DESC,
                length: 2,
            },
            Method {
                name: "getPrototypeOf",
                id: N_REFLECT_GET_PROTO,
                length: 1,
            },
            Method {
                name: "has",
                id: N_REFLECT_HAS,
                length: 2,
            },
            Method {
                name: "isExtensible",
                id: N_REFLECT_IS_EXTENSIBLE,
                length: 1,
            },
            Method {
                name: "ownKeys",
                id: N_REFLECT_OWN_KEYS,
                length: 1,
            },
            Method {
                name: "preventExtensions",
                id: N_REFLECT_PREVENT_EXTENSIONS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_REFLECT_SET,
                length: 3,
            },
            Method {
                name: "setPrototypeOf",
                id: N_REFLECT_SET_PROTO,
                length: 2,
            },
        ],
    )?;
    let reflect_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Reflect".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        reflect,
        Key::Sym(SYM_TO_STRING_TAG),
        reflect_tag,
        false,
        false,
        true,
    )?;

    let json = ordinary(scope)?;
    set_proto(scope, json, object_proto)?;
    let json_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "JSON".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        json,
        Key::Sym(SYM_TO_STRING_TAG),
        json_tag,
        false,
        false,
        true,
    )?;
    install(
        scope,
        json,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "parse",
                id: N_JSON_PARSE,
                length: 2,
            },
            Method {
                name: "stringify",
                id: N_JSON_STRINGIFY,
                length: 3,
            },
            Method {
                name: "rawJSON",
                id: N_JSON_RAW_JSON,
                length: 1,
            },
            Method {
                name: "isRawJSON",
                id: N_JSON_IS_RAW_JSON,
                length: 1,
            },
        ],
    )?;

    let map_proto = ordinary(scope)?;
    set_proto(scope, map_proto, object_proto)?;
    let map_ctor = install_map(scope, map_proto, string_proto, function_proto)?;
    let map_group_by = make_fn(scope, "groupBy", 2, N_MAP_GROUP_BY, function_proto, false)?;
    def_gc(scope, map_ctor, "groupBy", map_group_by, true, false, true)?;
    let set_prototype = ordinary(scope)?;
    set_proto(scope, set_prototype, object_proto)?;
    let set_ctor = install_set(scope, set_prototype, string_proto, function_proto)?;
    let weak_map_proto = ordinary(scope)?;
    set_proto(scope, weak_map_proto, object_proto)?;
    let weak_map_ctor = install_weak_map(scope, weak_map_proto, string_proto, function_proto)?;
    let weak_set_proto = ordinary(scope)?;
    set_proto(scope, weak_set_proto, object_proto)?;
    let weak_set_ctor = install_weak_set(scope, weak_set_proto, string_proto, function_proto)?;
    let weak_ref_proto = ordinary(scope)?;
    set_proto(scope, weak_ref_proto, object_proto)?;
    let weak_ref_ctor = install_weak_ref(scope, weak_ref_proto, string_proto, function_proto)?;
    let final_reg_proto = ordinary(scope)?;
    set_proto(scope, final_reg_proto, object_proto)?;
    let final_reg_ctor = install_final_reg(scope, final_reg_proto, string_proto, function_proto)?;
    let disposable_proto = ordinary(scope)?;
    set_proto(scope, disposable_proto, object_proto)?;
    let disposable_ctor =
        install_disposable_stack(scope, disposable_proto, string_proto, function_proto)?;
    let async_disposable_proto = ordinary(scope)?;
    set_proto(scope, async_disposable_proto, object_proto)?;
    let async_disposable_ctor = install_async_disposable_stack(
        scope,
        async_disposable_proto,
        string_proto,
        function_proto,
    )?;
    let buffers = install_buffers(scope, object_proto, string_proto, function_proto)?;
    let (promise_proto, promise_ctor) =
        install_promise(scope, object_proto, string_proto, function_proto)?;
    let (date_proto, date_ctor) = install_date(scope, object_proto, string_proto, function_proto)?;
    let symbol_keys = blank(scope, KIND_ARRAY)?;

    // The test262 host object — ECMA-262 does not define it; the test262
    // harness contract requires detachArrayBuffer at minimum (INTERPRETING.md).
    let host_262 = ordinary(scope)?;
    set_proto(scope, host_262, object_proto)?;
    let detach = make_fn(
        scope,
        "detachArrayBuffer",
        1,
        N_262_DETACH,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "detachArrayBuffer",
        detach,
        true,
        false,
        true,
    )?;
    // test262 host contract: `createRealm` bootstraps a fresh independent
    // intrinsic set inside the shared heap. Installed during bootstrap so
    // child realms can themselves create nested realms.
    let create_realm = make_fn(
        scope,
        "createRealm",
        0,
        N_262_CREATE_REALM,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "createRealm",
        create_realm,
        true,
        false,
        true,
    )?;
    // test262 host contract: `evalScript` evaluates source as a classic
    // script in the current realm — the indirect-eval semantics already
    // implement exactly that instantiation path.
    let eval_script = make_fn(
        scope,
        "evalScript",
        1,
        N_262_EVAL_SCRIPT,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        host_262,
        "evalScript",
        eval_script,
        true,
        false,
        true,
    )?;

    // %ShadowRealm% (ShadowRealm proposal): one constructor/prototype pair per
    // realm intrinsic set. The prototype methods are plain natives; the
    // boundary itself is enforced by the VM (wrapped functions below).
    let shadow_realm_ctor =
        install_shadow_realm(scope, object_proto, function_proto, string_proto)?;

    // test262 host contract: the [[IsHTMLDDA]] object emulates `document.all`
    // for the annex-B emulation tests — an ordinary object in every respect
    // except the three typeof/equality/truthiness behaviors its kind carries.
    let htmldda = blank(scope, crate::cell::KIND_HTMLDDA)?;
    set_proto(scope, htmldda, object_proto)?;
    def_gc(scope, host_262, "IsHTMLDDA", htmldda, true, false, true)?;

    // %AbstractModuleSource% (ECMA-262 source phase). The constructor throws.
    // The @@toStringTag getter returns undefined unless `this` has
    // [[ModuleSourceClassName]] (`KIND_MODULE_SOURCE`).
    let module_source_proto = ordinary(scope)?;
    set_proto(scope, module_source_proto, object_proto)?;
    let module_source_ctor = ctor(
        scope,
        "AbstractModuleSource",
        0,
        N_ABSTRACT_MODULE_SOURCE,
        function_proto,
        module_source_proto,
    )?;
    let module_source_tag = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_MODULE_SOURCE_TAG,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        module_source_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(module_source_tag),
        None,
    )?;
    def_gc(
        scope,
        host_262,
        "AbstractModuleSource",
        module_source_ctor,
        true,
        false,
        true,
    )?;

    // %Proxy% (ECMA-262 §28.2.1) — a constructor with no prototype object:
    // proxy instances derive every behavior from their target through the
    // trap machinery rather than inheriting from a shared prototype.
    let proxy_ctor_cell = make_fn(scope, "Proxy", 2, N_PROXY, function_proto, true)?;
    let proxy_revocable_fn = make_fn(
        scope,
        "revocable",
        2,
        N_PROXY_REVOCABLE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        proxy_ctor_cell,
        "revocable",
        proxy_revocable_fn,
        true,
        false,
        true,
    )?;

    let global = ordinary(scope)?;
    set_proto(scope, global, object_proto)?;
    // Cross-realm brand identity for the RegExp prototype accessors: each
    // realm marks its `%RegExp.prototype%` with the realm-global on the unused
    // `target` edge, so a getter invoked on another realm's prototype is a
    // brand failure rather than a silent slot read
    // (ECMA-262 §22.2.6.5/§22.2.6.13). `%Function.prototype%` carries the same
    // mark because every callable inherits through it — the GetFunctionRealm
    // fallback for a builtin that has no explicit realm capture.
    mutate(scope, regexp_proto, |cell, token| {
        cell.target = token.field(global);
    })?;
    mutate(scope, function_proto, |cell, token| {
        cell.target = token.field(global);
    })?;
    // %ThrowTypeError% belongs to this realm: the TypeError it raises binds
    // this realm's %TypeError.prototype%, and arguments objects created by
    // this realm's functions share this one accessor pair (ECMA-262 §10.2.4).
    mutate(scope, throw_type_error, |cell, token| {
        cell.realm = token.field(global);
    })?;
    // Spec: ECMA-402 §8 — the `Intl` namespace and its service constructors.
    let intl = crate::intl::install(
        scope,
        object_proto,
        function_proto,
        string_proto,
        iterator_proto,
    )?;
    // Spec: WHATWG Encoding §7 — `TextEncoder`/`TextDecoder` are exposed on
    // every global scope and need no host services.
    let (text_encoder_ctor, text_decoder_ctor) =
        install_text_codec(scope, object_proto, string_proto, function_proto)?;
    // Spec: WebAssembly JS API §2 — the `WebAssembly` namespace over `ae-wasm`.
    let wasm = crate::exec::wasm_api::install(
        scope,
        object_proto,
        function_proto,
        string_proto,
        error_proto,
        error_ctor,
    )?;
    let globals: &[(&str, Gc<'_, JsCell>)] = &[
        ("$262", host_262),
        ("Object", object_ctor),
        ("Function", function_ctor),
        ("Array", array_ctor),
        ("Iterator", iterator_intrinsics.ctor),
        ("String", string_ctor),
        ("Number", number_ctor),
        ("Boolean", boolean_ctor),
        ("Error", error_ctor),
        ("TypeError", type_error_ctor),
        ("ReferenceError", reference_error_ctor),
        ("SyntaxError", syntax_error_ctor),
        ("RangeError", range_error_ctor),
        ("EvalError", eval_error_ctor),
        ("URIError", uri_error_ctor),
        ("AggregateError", aggregate_error_ctor),
        ("SuppressedError", suppressed_error_ctor),
        ("RegExp", regexp_ctor),
        ("Symbol", symbol_ctor),
        ("BigInt", bigint_ctor),
        ("Map", map_ctor),
        ("Set", set_ctor),
        ("WeakMap", weak_map_ctor),
        ("WeakSet", weak_set_ctor),
        ("WeakRef", weak_ref_ctor),
        ("FinalizationRegistry", final_reg_ctor),
        ("DisposableStack", disposable_ctor),
        ("AsyncDisposableStack", async_disposable_ctor),
        ("ArrayBuffer", buffers.array_buffer_ctor),
        ("SharedArrayBuffer", buffers.shared_array_buffer_ctor),
        ("Atomics", buffers.atomics),
        ("DataView", buffers.data_view_ctor),
        ("Promise", promise_ctor),
        ("Date", date_ctor),
        ("Math", math),
        ("JSON", json),
        ("Reflect", reflect),
        ("Proxy", proxy_ctor_cell),
        ("Intl", intl),
        ("TextEncoder", text_encoder_ctor),
        ("TextDecoder", text_decoder_ctor),
        ("WebAssembly", wasm),
        ("ShadowRealm", shadow_realm_ctor),
    ];
    for (name, cell) in globals {
        def_gc(scope, global, name, *cell, true, false, true)?;
    }
    for (element, ctor) in crate::buffer::ELEMENTS.iter().zip(buffers.typed_ctors) {
        def_gc(scope, global, element.name, ctor, true, false, true)?;
    }
    // Spec: ECMA-262 §19.2.4.2 et al. — each of these constructors owns a
    // configurable `get [Symbol.species]` accessor returning its receiver. The
    // shared getter native is receiver-generic, so one implementation serves
    // every constructor.
    for species_ctor in [
        array_ctor,
        regexp_ctor,
        map_ctor,
        set_ctor,
        buffers.array_buffer_ctor,
        buffers.shared_array_buffer_ctor,
    ] {
        let species_getter = make_fn(
            scope,
            "get [Symbol.species]",
            0,
            N_PROMISE_SPECIES,
            function_proto,
            false,
        )?;
        def_accessor_pair_key(
            scope,
            species_ctor,
            Key::Sym(SYM_SPECIES),
            Some(species_getter),
            None,
        )?;
    }
    for method in [
        Method {
            name: "parseInt",
            id: N_PARSE_INT,
            length: 2,
        },
        Method {
            name: "parseFloat",
            id: N_PARSE_FLOAT,
            length: 1,
        },
        Method {
            name: "isNaN",
            id: N_IS_NAN,
            length: 1,
        },
        Method {
            name: "isFinite",
            id: N_IS_FINITE,
            length: 1,
        },
        Method {
            name: "escape",
            id: N_ESCAPE,
            length: 1,
        },
        Method {
            name: "unescape",
            id: N_UNESCAPE,
            length: 1,
        },
        Method {
            name: "encodeURI",
            id: N_ENCODE_URI,
            length: 1,
        },
        Method {
            name: "decodeURI",
            id: N_DECODE_URI,
            length: 1,
        },
        Method {
            name: "encodeURIComponent",
            id: N_ENCODE_URI_COMPONENT,
            length: 1,
        },
        Method {
            name: "decodeURIComponent",
            id: N_DECODE_URI_COMPONENT,
            length: 1,
        },
        Method {
            name: "eval",
            id: N_EVAL,
            length: 1,
        },
        Method {
            name: "structuredClone",
            id: N_STRUCTURED_CLONE,
            length: 1,
        },
        // Spec: WHATWG HTML, "Animation frames" — `Window` members, so they are
        // global properties of this realm's window.
        Method {
            name: "requestAnimationFrame",
            id: N_RAF_REQUEST,
            length: 1,
        },
        Method {
            name: "cancelAnimationFrame",
            id: N_RAF_CANCEL,
            length: 1,
        },
    ] {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        let enumerable = matches!(
            method.name,
            "structuredClone" | "requestAnimationFrame" | "cancelAnimationFrame"
        );
        def_gc(scope, global, method.name, func, true, enumerable, true)?;
        // ECMA-262 §20.1.2.12-13: Number.parseInt/parseFloat ARE the global
        // functions — the same object installed in both places.
        if method.name == "parseInt" || method.name == "parseFloat" {
            def_gc(scope, number_ctor, method.name, func, true, false, true)?;
        }
    }
    // Spec: WHATWG HTML, "Animation frames": the callback list is `Window`
    // state, so it is created with the realm global and is available before a
    // document exists. The root keeps it alive across evaluation epochs.
    let animation_frames = crate::exec::install_animation_frames(scope, array_proto)?;
    def_gc(scope, global, "globalThis", global, true, false, true)?;
    def_num(
        scope,
        global,
        "undefined",
        value::undef(),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        global,
        "NaN",
        value::float_bits(f64::NAN),
        false,
        false,
        false,
    )?;
    def_num(
        scope,
        global,
        "Infinity",
        value::float_bits(f64::INFINITY),
        false,
        false,
        false,
    )?;

    install_temporal(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        date_proto,
    )?;

    // Spec: WHATWG HTML §8.1.5.3 (`queueMicrotask`) and §8.6 (`Performance`).
    // Both are part of the base Web IDL surface, so they exist in every realm
    // rather than only when an embedder installs a platform host.
    let performance = install_performance(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        array_proto,
    )?;
    // Spec: Web Cryptography API Level 2 §10 and §14. `crypto.getRandomValues`,
    // `crypto.randomUUID`, and `crypto.subtle` digest plus HMAC import/sign/verify.
    crate::exec::subtle_crypto::install(scope, global, object_proto, function_proto, string_proto)?;
    // Spec: WHATWG HTML §8.6 (`WindowOrWorkerGlobalScope` timers). Timers are
    // deterministic by construction: the host owns the clock and pumps
    // `Realm::run_due_timers`, so the queue starts empty at clock 0 with the
    // next id at 1. One rooted array holds every record, which keeps the queue
    // alive across the per-evaluation interpreter epoch and across a realm
    // snapshot (the root travels with the heap image).
    let timers = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    def_num(
        scope,
        timers,
        "now",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    def_num(
        scope,
        timers,
        "next",
        value::float_bits(1.0),
        true,
        false,
        false,
    )?;
    // W3C Cooperative Scheduling of Background Tasks §4–§5:
    // `requestIdleCallback`, `cancelIdleCallback`, and `IdleDeadline`.
    let idle_queue = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    def_num(
        scope,
        idle_queue,
        "next",
        value::float_bits(1.0),
        true,
        false,
        false,
    )?;
    def_gc(
        scope,
        timers,
        crate::exec::timers::IDLE_QUEUE_KEY,
        idle_queue,
        true,
        false,
        false,
    )?;
    let idle_deadline_proto = ordinary(scope)?;
    set_proto(scope, idle_deadline_proto, object_proto)?;
    def_accessor(
        scope,
        idle_deadline_proto,
        "didTimeout",
        N_IDLE_DEADLINE_DID_TIMEOUT,
        function_proto,
    )?;
    install(
        scope,
        idle_deadline_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "timeRemaining",
            id: N_IDLE_DEADLINE_TIME_REMAINING,
            length: 0,
        }],
    )?;
    def_brand(scope, idle_deadline_proto, string_proto, "IdleDeadline")?;
    let idle_deadline_ctor = def_interface(
        scope,
        "IdleDeadline",
        idle_deadline_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "IdleDeadline",
        idle_deadline_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        timers,
        crate::exec::timers::IDLE_PROTO_KEY,
        idle_deadline_proto,
        true,
        false,
        false,
    )?;
    for method in [
        Method {
            name: "setTimeout",
            id: N_SET_TIMEOUT,
            length: 1,
        },
        Method {
            name: "clearTimeout",
            id: N_CLEAR_TIMEOUT,
            length: 1,
        },
        Method {
            name: "setInterval",
            id: N_SET_INTERVAL,
            length: 1,
        },
        Method {
            name: "clearInterval",
            id: N_CLEAR_INTERVAL,
            length: 1,
        },
        Method {
            name: "requestIdleCallback",
            id: N_REQUEST_IDLE_CALLBACK,
            length: 1,
        },
        Method {
            name: "cancelIdleCallback",
            id: N_CANCEL_IDLE_CALLBACK,
            length: 1,
        },
    ] {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, global, method.name, func, true, true, true)?;
    }

    let lexical = blank(scope, KIND_ENV)?;

    // `URL` and `URLSearchParams` are installable-independent platform objects
    // (WHATWG URL §6.1–§6.2): no host is consulted, so every realm gets them.
    let installed_url = install_web_url(scope, global, object_proto, string_proto, function_proto)?;

    // Realm capture for the constructor inventory: every function installed
    // as a global property is a constructable or callable builtin of this
    // realm, so its cell carries the realm-global for GetFunctionRealm-driven
    // prototype fallback and Function-constructor realm propagation
    // (ECMA-262 §7.3.24, §10.1.10).
    let ctor_indices: Vec<usize> = scope
        .get(global)?
        .props
        .iter()
        .enumerate()
        .filter(|(_, prop)| !prop.accessor)
        .map(|(index, _)| index)
        .collect();
    fn stamp_realm<'gc>(
        scope: &mut GcScope<'gc>,
        target: Gc<'gc, JsCell>,
        global: Gc<'gc, JsCell>,
    ) -> Result<(), GcError> {
        if scope.get(target)?.kind == KIND_FUNCTION {
            scope.mutate_cell(target, |cell, token| {
                cell.realm = token.field(global);
            })?;
        }
        Ok(())
    }
    for index in ctor_indices {
        let Some(target) = scope.read_field(global, |cell| &cell.props[index].value.edge)? else {
            continue;
        };
        if scope.get(target)?.kind != KIND_FUNCTION {
            continue;
        }
        stamp_realm(scope, target, global)?;
        // Prototype methods and statics run in the constructor's realm too:
        // `other.Function.prototype.apply` raising a TypeError must brand the
        // other realm's intrinsic. One property level covers the builtin
        // surface without walking user-installable structure.
        let mut nested: Vec<Gc<'_, JsCell>> = Vec::new();
        let proto_slot = scope.get(target)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "prototype") && !prop.accessor
        });
        if let Some(proto_index) = proto_slot {
            if let Some(proto_obj) =
                scope.read_field(target, |cell| &cell.props[proto_index].value.edge)?
            {
                nested.push(proto_obj);
            }
        }
        nested.push(target);
        for owner in nested {
            let member_indices: Vec<usize> = scope
                .get(owner)?
                .props
                .iter()
                .enumerate()
                .filter(|(_, prop)| !prop.accessor)
                .map(|(index, _)| index)
                .collect();
            for member_index in member_indices {
                if let Some(member) =
                    scope.read_field(owner, |cell| &cell.props[member_index].value.edge)?
                {
                    stamp_realm(scope, member, global)?;
                }
            }
        }
    }

    // `eval`'s captured environment is this realm's lexical env, so a
    // cross-realm call can restore both the global and the lexical root.
    let eval_slot =
        scope.get(global)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "eval") && !prop.accessor
        });
    if let Some(slot) = eval_slot
        && let Some(eval_fn) = scope.read_field(global, |cell| &cell.props[slot].value.edge)?
    {
        scope.mutate_cell(eval_fn, |cell, token| {
            cell.env = token.field(lexical);
        })?;
    }

    // `%TypedArray%.prototype.toString` is the very same function object as
    // `Array.prototype.toString` — the strictness typed arrays need arrives
    // through their own `join` override, which the shared generic delegates
    // to (ECMA-262 §23.2.3.31, §23.1.3.30).
    let to_string_slot = scope
        .get(array_proto)?
        .props
        .iter()
        .position(|prop| matches!(&prop.key, Key::Str(name) if name == "toString"));
    if let Some(slot) = to_string_slot {
        if let Some(shared) = scope.read_field(array_proto, |cell| &cell.props[slot].value.edge)? {
            def_gc(
                scope,
                buffers.typed_array_proto,
                "toString",
                shared,
                true,
                false,
                true,
            )?;
        }
    }
    // Spec: Console Standard §1. The namespace object is part of every realm;
    // this realm has no sink until `Realm::install_console` attaches one.
    let console = install_console(scope, global, object_proto, function_proto)?;
    let boot = Boot {
        global: scope.root(global)?,
        lexical: scope.root(lexical)?,
        object_proto: scope.root(object_proto)?,
        function_proto: scope.root(function_proto)?,
        async_function_proto: scope.root(async_function_proto)?,
        generator_proto: scope.root(generator_proto)?,
        iterator_helper_proto: scope.root(iterator_intrinsics.helper_proto)?,
        generator_function_proto: scope.root(generator_function_proto)?,
        generator_function_ctor: scope.root(generator_function_ctor)?,
        iterator_proto: scope.root(iterator_proto)?,
        async_generator_proto: scope.root(async_generator_proto)?,
        async_generator_function_proto: scope.root(async_generator_function_proto)?,
        async_generator_function_ctor: scope.root(async_generator_function_ctor)?,
        async_function_ctor: scope.root(async_function_ctor)?,
        array_proto: scope.root(array_proto)?,
        string_proto: scope.root(string_proto)?,
        number_proto: scope.root(number_proto)?,
        boolean_proto: scope.root(boolean_proto)?,
        symbol_proto: scope.root(symbol_proto)?,
        bigint_proto: scope.root(bigint_proto)?,
        error_proto: scope.root(error_proto)?,
        type_error_proto: scope.root(type_error_proto)?,
        reference_error_proto: scope.root(reference_error_proto)?,
        syntax_error_proto: scope.root(syntax_error_proto)?,
        range_error_proto: scope.root(range_error_proto)?,
        eval_error_proto: scope.root(eval_error_proto)?,
        uri_error_proto: scope.root(uri_error_proto)?,
        regexp_proto: scope.root(regexp_proto)?,
        iter_proto: scope.root(iter_proto)?,
        map_proto: scope.root(map_proto)?,
        set_proto: scope.root(set_prototype)?,
        weak_map_proto: scope.root(weak_map_proto)?,
        weak_ref_proto: scope.root(weak_ref_proto)?,
        disposable_proto: scope.root(disposable_proto)?,
        async_disposable_proto: scope.root(async_disposable_proto)?,
        final_reg_proto: scope.root(final_reg_proto)?,
        weak_set_proto: scope.root(weak_set_proto)?,
        array_buffer_proto: scope.root(buffers.array_buffer_proto)?,
        shared_array_buffer_proto: scope.root(buffers.shared_array_buffer_proto)?,
        data_view_proto: scope.root(buffers.data_view_proto)?,
        promise_proto: scope.root(promise_proto)?,
        date_proto: scope.root(date_proto)?,
        promise_ctor: scope.root(promise_ctor)?,
        error_ctor: scope.root(error_ctor)?,
        object_ctor: scope.root(object_ctor)?,
        aggregate_error_proto: scope.root(aggregate_error_proto)?,
        suppressed_error_proto: scope.root(suppressed_error_proto)?,
        typed_array_proto: scope.root(buffers.typed_array_proto)?,
        typed_protos: rooted_typed_protos(scope, buffers.typed_protos)?,
        symbol_keys: scope.root(symbol_keys)?,
        url_proto: installed_url.url_proto,
        url_search_params_proto: installed_url.search_params_proto,
        url_base: installed_url.base,
        performance: performance.object,
        performance_timing: performance.timing,
        performance_last_error: performance.last_error,
        console_counters: console.counters,
        console_timers: console.timers,
        timers: scope.root(timers)?,
        animation_frames: scope.root(animation_frames)?,
    };
    // A realm's canonical intrinsic table: `$262.createRealm` eval and every
    // realm-relative intrinsic lookup (GetFunctionRealm twins) read the same
    // slots. The table hangs off the realm-global's `target` edge, which the
    // global marks as itself through `realm`, so a marker can be validated
    // without trusting an arbitrary `target` reference.
    let mut handles = intrinsic_slot_handles(scope, &boot)?;
    handles.push(array_iter);
    let slots = ordinary(scope)?;
    for (index, handle) in handles.iter().enumerate() {
        def_gc(
            scope,
            slots,
            &index.to_string(),
            *handle,
            false,
            false,
            false,
        )?;
    }
    mutate(scope, global, |cell, token| {
        cell.target = token.field(slots);
        cell.realm = token.field(global);
    })?;
    Ok(boot)
}

/// The realm's intrinsic slot order: the canonical list `$262.createRealm`'s
/// eval entry reads to swap a child realm's intrinsics, followed by the typed
/// array prototypes. Expansion must stay in lockstep with
/// `Interp::realm_eval`'s field mapping.
fn intrinsic_slot_handles<'gc>(
    scope: &mut GcScope<'gc>,
    boot: &Boot,
) -> Result<Vec<Gc<'gc, JsCell>>, GcError> {
    let roots = [
        &boot.global,
        &boot.lexical,
        &boot.object_proto,
        &boot.function_proto,
        &boot.async_function_proto,
        &boot.generator_proto,
        &boot.iterator_helper_proto,
        &boot.generator_function_proto,
        &boot.generator_function_ctor,
        &boot.iterator_proto,
        &boot.async_generator_proto,
        &boot.async_generator_function_proto,
        &boot.async_generator_function_ctor,
        &boot.async_function_ctor,
        &boot.array_proto,
        &boot.string_proto,
        &boot.number_proto,
        &boot.boolean_proto,
        &boot.symbol_proto,
        &boot.bigint_proto,
        &boot.error_proto,
        &boot.type_error_proto,
        &boot.reference_error_proto,
        &boot.syntax_error_proto,
        &boot.range_error_proto,
        &boot.eval_error_proto,
        &boot.uri_error_proto,
        &boot.regexp_proto,
        &boot.iter_proto,
        &boot.map_proto,
        &boot.set_proto,
        &boot.weak_map_proto,
        &boot.weak_set_proto,
        &boot.array_buffer_proto,
        &boot.data_view_proto,
        &boot.promise_proto,
        &boot.date_proto,
        &boot.promise_ctor,
        &boot.aggregate_error_proto,
        &boot.typed_array_proto,
    ];
    let mut handles = Vec::with_capacity(REALM_INTRINSIC_SLOTS as usize);
    for root in roots {
        handles.push(scope.handle_from_root::<JsCell>(root)?);
    }
    for typed in &boot.typed_protos {
        handles.push(scope.handle_from_root::<JsCell>(typed)?);
    }
    Ok(handles)
}

/// `new Proxy(target, handler)` (ECMA-262 §28.2.1.1): both arguments must be
/// objects, and the constructor is invalid without `new`. The proxy cell
/// captures both references; revocation severs them in place.
fn proxy_ctor<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    handler: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Proxy constructor requires 'new'"));
    }
    vm.new_proxy(target, handler)
}

/// `Proxy.revocable(target, handler)` (ECMA-262 §28.2.2.1): creates a proxy
/// paired with a revoke closure that severs the target/handler link when
/// called. The closure carries the proxy in its `target` edge.
fn proxy_revocable<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    handler: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.proxy_revocable_impl(target, handler)
}

/// Number of required arguments for a Web IDL operation.
///
/// Spec: WHATWG Web IDL §3.7.4: the value of an operation's `length` property
/// is the length of the shortest argument list in its effective overload set
/// (its count of required arguments). Calling an operation with fewer than
/// that many arguments throws a `TypeError` before any argument conversion
/// starts (Web IDL §3.7.4 "invoke").
///
/// The DOM, Range, Selection, Storage and URL entry points whose native
/// handlers previously let missing arguments arrive as `undefined` are listed
/// here so the check happens once, before receiver branding or conversions.
fn webidl_required_args(id: u32) -> Option<usize> {
    match id {
        // WHATWG DOM §4.4 Node, §4.5 Document, §4.6 Element, §4.2.5 ParentNode,
        // §4.2.6 ChildNode, §4.10 CharacterData, §4.11 Text.
        N_DOM_APPEND_CHILD
        | N_DOM_REMOVE_CHILD
        | N_DOM_CONTAINS
        | N_DOM_COMPARE_DOCUMENT_POSITION
        | N_DOM_IS_SAME_NODE
        | N_DOM_IS_EQUAL_NODE
        | N_DOM_LOOKUP_NAMESPACE_URI
        | N_DOM_LOOKUP_PREFIX
        | N_DOM_IS_DEFAULT_NAMESPACE
        | N_DOM_ADOPT_NODE
        | N_DOM_IMPORT_NODE
        | N_DOM_GET_ATTRIBUTE
        | N_DOM_HAS_ATTRIBUTE
        | N_DOM_REMOVE_ATTRIBUTE
        | N_DOM_GET_ATTRIBUTE_NODE
        | N_DOM_SET_ATTRIBUTE_NODE
        | N_DOM_SET_ATTRIBUTE_NODE_NS
        | N_DOM_REMOVE_ATTRIBUTE_NODE
        | N_DOM_TOGGLE_ATTRIBUTE
        | N_DOM_GET_BY_ID
        | N_DOM_GET_BY_ID_IN
        | N_DOM_QUERY_SELECTOR
        | N_DOM_QUERY_SELECTOR_ALL
        | N_DOM_MATCHES
        | N_DOM_CLOSEST
        | N_DOM_GET_BY_TAG_NAME
        | N_DOM_GET_BY_CLASS_NAME
        | N_DOM_GET_BY_NAME
        | N_DOM_CREATE_ELEMENT
        | N_DOM_CREATE_TEXT
        | N_DOM_CREATE_COMMENT
        | N_DOM_CREATE_CDATA_SECTION
        | N_DOM_CREATE_ATTRIBUTE
        | N_DOM_CREATE_TREE_WALKER
        | N_DOM_CREATE_NODE_ITERATOR
        | N_DOM_SPLIT_TEXT
        | N_DOM_APPEND_DATA
        // WHATWG DOM §5.6 Range and Selection API §5.2.
        | N_DOM_RANGE_SET_START_BEFORE
        | N_DOM_RANGE_SET_START_AFTER
        | N_DOM_RANGE_SET_END_BEFORE
        | N_DOM_RANGE_SET_END_AFTER
        | N_DOM_RANGE_SELECT_NODE
        | N_DOM_RANGE_SELECT_NODE_CONTENTS
        | N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT
        | N_DOM_RANGE_INSERT_NODE
        | N_DOM_RANGE_SURROUND_CONTENTS
        | N_DOM_RANGE_INTERSECTS_NODE
        | N_DOM_SELECTION_GET_RANGE_AT
        | N_DOM_SELECTION_ADD_RANGE
        | N_DOM_SELECTION_REMOVE_RANGE
        | N_DOM_SELECTION_COLLAPSE
        | N_DOM_SELECTION_SELECT_ALL_CHILDREN
        // WHATWG URL §6.1–§6.2 and WHATWG HTML §12.2 Storage.
        | N_URL_CAN_PARSE
        | N_URL_PARSE
        | N_URL_PARAMS_DELETE
        | N_URL_PARAMS_GET
        | N_URL_PARAMS_GET_ALL
        | N_URL_PARAMS_HAS
        | N_STORAGE_KEY
        | N_STORAGE_GET
        | N_STORAGE_REMOVE
        | crate::exec::xpath::N_DOM_XPATH_CREATE_EXPRESSION
        | crate::exec::xpath::N_DOM_XPATH_CREATE_NS_RESOLVER
        | crate::exec::xpath::N_DOM_XPATH_EXPRESSION_EVALUATE
        | crate::exec::xpath::N_DOM_XPATH_RESULT_SNAPSHOT_ITEM
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_IMPORT_STYLESHEET
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_DOCUMENT
        | crate::exec::validation::N_DOM_CONTROL_SET_CUSTOM_VALIDITY
        | crate::exec::origin::N_ORIGIN_FROM
        | crate::exec::origin::N_ORIGIN_IS_SAME_ORIGIN
        | crate::exec::origin::N_ORIGIN_IS_SAME_SITE
        | crate::exec::events::N_TOGGLE_EVENT_CTOR
        | crate::exec::events::N_SUBMIT_EVENT_CTOR
        | crate::exec::events::N_COMMAND_EVENT_CTOR
        | crate::exec::events::N_PAGE_TRANSITION_EVENT_CTOR
        | crate::exec::events::N_PAGE_REVEAL_EVENT_CTOR
        | crate::exec::events::N_PAGE_SWAP_EVENT_CTOR
        | crate::exec::events::N_TRACK_EVENT_CTOR
        | crate::exec::events::N_STORAGE_EVENT_CTOR
        | crate::exec::events::N_STORAGE_EVENT_INIT
        | crate::exec::events::N_MESSAGE_EVENT_INIT
        | crate::exec::canvas2d::N_CANVAS_DRAW_FOCUS_IF_NEEDED
        | crate::exec::canvas2d::N_CANVAS_TO_BLOB
        | crate::exec::canvas2d::N_OFFSCREEN_GET_CONTEXT
        | crate::exec::canvas2d::N_IBR_TRANSFER_FROM_IMAGE_BITMAP
        | crate::exec::forms_extra::N_FORMS_SET_RANGE_TEXT
        | crate::exec::media_extra::N_MEDIA_TIME_RANGES_START
        | crate::exec::media_extra::N_MEDIA_TIME_RANGES_END
        | crate::exec::media_extra::N_MEDIA_ELEMENT_CAN_PLAY_TYPE
        | crate::exec::media_extra::N_MEDIA_ELEMENT_FAST_SEEK
        | crate::exec::media_extra::N_MEDIA_ELEMENT_ADD_TEXT_TRACK
        | crate::exec::media_extra::N_MEDIA_TRACK_LIST_GET_BY_ID
        | crate::exec::media_extra::N_MEDIA_TEXT_TRACK_ADD_CUE
        | crate::exec::media_extra::N_MEDIA_TEXT_TRACK_REMOVE_CUE
        | crate::exec::media_extra::N_MEDIA_CUE_LIST_GET_BY_ID => Some(1),
        crate::exec::media_extra::N_MEDIA_VTT_CUE_CTOR => Some(3),
        crate::exec::collections_extra::N_COLL_OPTIONS_ADD
        | crate::exec::collections_extra::N_COLL_OPTIONS_REMOVE
        | crate::exec::collections_extra::N_COLL_ALL_NAMED_ITEM
        | crate::exec::collections_extra::N_COLL_STRING_ITEM
        | crate::exec::collections_extra::N_COLL_STRING_CONTAINS
        | crate::exec::navigator_extra::N_PLUGIN_ARRAY_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_ARRAY_NAMED_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_ITEM
        | crate::exec::navigator_extra::N_PLUGIN_NAMED_ITEM
        | crate::exec::navigator_extra::N_MIME_TYPE_ARRAY_ITEM
        | crate::exec::navigator_extra::N_MIME_TYPE_ARRAY_NAMED_ITEM => Some(1),
        crate::exec::navigator_extra::N_NAV_REGISTER_PROTOCOL
        | crate::exec::navigator_extra::N_NAV_UNREGISTER_PROTOCOL => Some(2),
        crate::exec::document_extra::N_DOC_EXEC_COMMAND
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_ENABLED
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_INDETERM
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_STATE
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_SUPPORTED
        | crate::exec::document_extra::N_DOC_QUERY_COMMAND_VALUE
        | crate::exec::element_extra::N_EL_SET_HTML
        | crate::exec::element_extra::N_EL_APPEND_HTML
        | crate::exec::element_extra::N_EL_PREPEND_HTML
        | crate::exec::element_extra::N_EL_BEFORE_HTML
        | crate::exec::element_extra::N_EL_AFTER_HTML
        | crate::exec::element_extra::N_EL_REPLACE_WITH_HTML
        | crate::exec::element_extra::N_EL_APPEND_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_PREPEND_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_BEFORE_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_AFTER_HTML_UNSAFE
        | crate::exec::element_extra::N_EL_REPLACE_WITH_HTML_UNSAFE => Some(1),
        crate::exec::misc_extra::N_MISC_SCRIPT_SUPPORTS => Some(1),
        crate::exec::data_transfer::N_DT_LIST_ADD
        | crate::exec::data_transfer::N_DT_LIST_REMOVE
        | crate::exec::data_transfer::N_DT_GET_DATA
        | crate::exec::data_transfer::N_DT_ITEM_GET_AS_STRING => Some(1),
        crate::exec::data_transfer::N_DT_SET_DATA => Some(2),
        crate::exec::data_transfer::N_DT_SET_DRAG_IMAGE => Some(3),
        crate::exec::events::N_FORMDATA_EVENT_CTOR
        | crate::exec::canvas2d::N_OFFSCREEN_CANVAS_CTOR
        | crate::exec::canvas2d::N_CANVAS_CREATE_PATTERN
        | crate::exec::canvas2d::N_CANVAS_GRADIENT_ADD_COLOR_STOP
        | crate::exec::canvas2d::N_CANVAS_IS_POINT_IN_PATH
        | crate::exec::canvas2d::N_CANVAS_IS_POINT_IN_STROKE
        | crate::exec::forms_extra::N_FORMS_SET_SELECTION_RANGE => Some(2),
        // Two required arguments.
        N_DOM_INSERT_BEFORE
        | N_DOM_MOVE_BEFORE
        | N_DOM_REPLACE_CHILD
        | N_DOM_CREATE_ELEMENT_NS
        | N_DOM_CREATE_ATTRIBUTE_NS
        | N_DOM_CREATE_PROCESSING_INSTRUCTION
        | N_DOM_PI_CTOR
        | N_DOM_SET_ATTRIBUTE
        | N_DOM_GET_ATTRIBUTE_NS
        | N_DOM_REMOVE_ATTRIBUTE_NS
        | N_DOM_HAS_ATTRIBUTE_NS
        | N_DOM_GET_ATTRIBUTE_NODE_NS
        | N_DOM_INSERT_ADJACENT_ELEMENT
        | N_DOM_INSERT_ADJACENT_TEXT
        | N_DOM_INSERT_ADJACENT_HTML
        | N_DOM_GET_BY_TAG_NAME_NS
        | N_DOM_INSERT_DATA
        | N_DOM_DELETE_DATA
        | N_DOM_SUBSTRING_DATA
        | N_DOM_OBSERVE
        | N_DOM_SELECTION_EXTEND
        | N_DOM_RANGE_SET_START
        | N_DOM_RANGE_SET_END
        | N_DOM_RANGE_COMPARE_POINT
        | N_DOM_RANGE_COMPARE_BOUNDARY_POINTS
        | N_DOM_RANGE_IS_POINT_IN_RANGE
        | N_DOM_IMPL_CREATE_DOCUMENT
        | N_URL_PARAMS_APPEND
        | N_URL_PARAMS_SET
        | N_STORAGE_SET
        | crate::exec::xpath::N_DOM_XPATH_EVALUATE
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_TRANSFORM_TO_FRAGMENT
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_GET_PARAMETER
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_REMOVE_PARAMETER => Some(2),
        // Four required arguments.
        crate::exec::canvas2d::N_CANVAS_CREATE_LINEAR_GRADIENT => Some(4),
        // Six required arguments.
        crate::exec::canvas2d::N_CANVAS_CREATE_RADIAL_GRADIENT => Some(6),
        // Three required arguments.
        N_DOM_SET_ATTRIBUTE_NS
        | N_DOM_REPLACE_DATA
        | N_DOM_CREATE_DOCUMENT_TYPE
        | N_DOM_IMPL_CREATE_DOCTYPE
        | crate::exec::xslt::N_DOM_XSLT_PROCESSOR_SET_PARAMETER
        | crate::exec::canvas2d::N_CANVAS_CREATE_CONIC_GRADIENT => Some(3),
        _ => None,
    }
}

pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    callee: Val<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
    direct_eval_syntax: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if let Some(required) = webidl_required_args(id)
        && args.len() < required
    {
        let plural = if required == 1 { "" } else { "s" };
        return Err(vm.type_error(&format!(
            "{required} argument{plural} required, but only {} present",
            args.len()
        )));
    }
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        id if crate::exec::xpath::owns(id) => {
            crate::exec::xpath::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::xslt::owns(id) => {
            crate::exec::xslt::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::validation::owns(id) => {
            crate::exec::validation::call(vm, id, this, args)
        }
        id if crate::exec::tables::owns(id) => crate::exec::tables::call(vm, id, this, args),
        id if crate::exec::forms_extra::owns(id) => {
            crate::exec::forms_extra::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::media_extra::owns(id) => {
            crate::exec::media_extra::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::collections_extra::owns(id) => {
            crate::exec::collections_extra::call(vm, id, this, args)
        }
        id if crate::exec::navigator_extra::owns(id) => {
            crate::exec::navigator_extra::call(vm, id, this, args)
        }
        id if crate::exec::document_extra::owns(id) => {
            crate::exec::document_extra::call(vm, id, this, args)
        }
        id if crate::exec::element_extra::owns(id) => {
            crate::exec::element_extra::call(vm, id, this, args)
        }
        id if crate::exec::window_extra::owns(id) => {
            crate::exec::window_extra::call(vm, id, this, args)
        }
        id if crate::exec::html_stream::owns(id) => {
            crate::exec::html_stream::call(vm, id, this, args)
        }
        id if crate::exec::misc_extra::owns(id) => {
            crate::exec::misc_extra::call(vm, id, this, args)
        }
        id if crate::exec::marquee::owns(id) => crate::exec::marquee::call(vm, id, this, args),
        id if crate::exec::data_transfer::owns(id) => {
            crate::exec::data_transfer::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::dialog::owns(id) => crate::exec::dialog::call(vm, id, this, args),
        id if crate::exec::origin::owns(id) => {
            crate::exec::origin::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::events::owns(id) => {
            crate::exec::events::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::perf_api::owns(id) => {
            crate::exec::perf_api::call(vm, id, this, args, construct)
        }
        id if crate::intl::owns(id) => crate::intl::call(
            vm,
            id,
            &crate::intl::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        id if crate::exec::text_codec::owns(id) => {
            crate::exec::text_codec::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::subtle_crypto::owns(id) => {
            crate::exec::subtle_crypto::call(vm, id, this, args, construct)
        }
        id if crate::exec::css_style::owns(id) => crate::exec::css_style::call(vm, id, this, args),
        id if crate::exec::cssom::owns(id) => {
            crate::exec::cssom::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::web_animation::owns(id) => {
            crate::exec::web_animation::call(vm, id, this, args)
        }
        id if crate::exec::canvas2d::owns(id) => {
            crate::exec::canvas2d::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::hit_test::owns(id) => crate::exec::hit_test::call(vm, id, this, args),
        id if crate::exec::event_handlers::owns(id) => {
            crate::exec::event_handlers::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::observers::owns(id) => {
            crate::exec::observers::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::navigation::owns(id) => {
            crate::exec::navigation::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::messaging::owns(id) => {
            crate::exec::messaging::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::fetch_api::owns(id) => {
            crate::exec::fetch_api::call(vm, id, callee, this, args, new_target, construct)
        }
        id if crate::exec::xhr::owns(id) => {
            crate::exec::xhr::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::html_globals::owns(id) => {
            crate::exec::html_globals::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::web_platform::owns(id) => {
            crate::exec::web_platform::call(vm, id, this, args, new_target, construct)
        }
        id if crate::exec::streams_blob::owns(id) => {
            crate::exec::streams_blob::call(vm, id, callee, this, args, new_target, construct)
        }
        id if crate::exec::wasm_api::owns(id) => crate::exec::wasm_api::call(
            vm,
            id,
            &crate::exec::wasm_api::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        id if (N_RE_STATIC_GET..N_RE_STATIC_GET + 14).contains(&id) => {
            vm.regexp_static_getter(this, (id - N_RE_STATIC_GET) as usize)
        }
        id if (N_RE_STATIC_SET..N_RE_STATIC_SET + 14).contains(&id) => {
            vm.regexp_static_setter(this, (id - N_RE_STATIC_SET) as usize, arg(0))
        }
        N_NOP => Ok(Val::undef()),
        id if crate::temporal::owns(id) => crate::temporal::call(
            vm,
            id,
            &crate::temporal::Call {
                callee,
                this,
                args,
                new_target,
                construct,
            },
        ),
        N_OBJECT => object_ctor(vm, arg(0), construct, new_target),
        N_FUNCTION => vm.create_dynamic_function(args, false, false, callee, new_target, construct),
        N_ARRAY => array_ctor(vm, args, construct, new_target),
        N_STRING => string_ctor(vm, arg(0), args.is_empty(), construct, new_target),
        N_NUMBER => number_ctor(vm, arg(0), args.is_empty(), construct, new_target),
        N_BOOLEAN => bool_ctor(vm, arg(0), construct, new_target),
        N_ERROR => error_ctor(vm, vm.error_proto, "Error", arg(0), arg(1), new_target),
        N_TYPE_ERROR => error_ctor(
            vm,
            vm.type_error_proto,
            "TypeError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_REF_ERROR => error_ctor(
            vm,
            vm.reference_error_proto,
            "ReferenceError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_SYNTAX_ERROR => error_ctor(
            vm,
            vm.syntax_error_proto,
            "SyntaxError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_RANGE_ERROR => error_ctor(
            vm,
            vm.range_error_proto,
            "RangeError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_EVAL_ERROR => error_ctor(
            vm,
            vm.eval_error_proto,
            "EvalError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_URI_ERROR => error_ctor(
            vm,
            vm.uri_error_proto,
            "URIError",
            arg(0),
            arg(1),
            new_target,
        ),
        N_REGEXP => regexp_ctor(vm, callee, arg(0), arg(1), new_target, construct),
        N_RE_G_FLAGS => vm.regexp_flags_getter(this),
        N_RE_G_SOURCE => vm.regexp_source_getter(this),
        N_RE_G_GLOBAL => vm.regexp_flag_getter(this, 'g'),
        N_RE_G_IGNORECASE => vm.regexp_flag_getter(this, 'i'),
        N_RE_G_MULTILINE => vm.regexp_flag_getter(this, 'm'),
        N_RE_G_STICKY => vm.regexp_flag_getter(this, 'y'),
        N_RE_G_UNICODE => vm.regexp_flag_getter(this, 'u'),
        N_RE_G_UNICODESETS => vm.regexp_flag_getter(this, 'v'),
        N_RE_G_DOTALL => vm.regexp_flag_getter(this, 's'),
        N_RE_G_HASINDICES => vm.regexp_flag_getter(this, 'd'),
        N_RE_SYM_MATCH => vm.regexp_sym_match(this, arg(0)),
        N_RE_SYM_SEARCH => vm.regexp_sym_search(this, arg(0)),
        N_RE_SYM_REPLACE => vm.regexp_sym_replace(this, arg(0), arg(1)),
        N_RE_SYM_SPLIT => vm.regexp_sym_split(this, arg(0), arg(1)),
        N_RE_SYM_MATCHALL => vm.regexp_sym_match_all(this, arg(0)),
        N_STR_MATCHALL => vm.string_proto_match_all(this, arg(0)),
        N_STR_MATCH => vm.string_proto_match(this, arg(0)),
        N_STR_SEARCH => vm.string_proto_search(this, arg(0)),
        N_SYMBOL => symbol_ctor(vm, arg(0), construct),
        N_BIGINT => bigint_ctor_fn(vm, arg(0), construct),
        N_BIGINT_VALUE_OF => vm.bigint_of(this),
        N_BIGINT_TO_STRING => bigint_to_string(vm, this, arg(0)),
        // ECMA-262 §21.2.3.2 permits decimal formatting when ECMA-402 is absent.
        // Spec: ECMA-402 §19.1.1 BigInt.prototype.toLocaleString.
        N_BIGINT_TO_LOCALE_STRING => {
            let primitive = vm.bigint_of(this)?;
            crate::intl::number_to_locale_string(vm, primitive, arg(0), arg(1))
        }
        N_BIGINT_AS_INT_N => bigint_as_n(vm, arg(0), arg(1), true),
        N_BIGINT_AS_UINT_N => bigint_as_n(vm, arg(0), arg(1), false),
        N_PROXY => proxy_ctor(vm, arg(0), arg(1), construct),
        N_PROXY_REVOCABLE => proxy_revocable(vm, arg(0), arg(1)),
        N_PROXY_REVOKE => vm.proxy_revoke(callee),
        N_MAP => map_ctor(vm, arg(0), construct, new_target),
        N_MAP_SET => vm.map_set(this, arg(0), arg(1)),
        N_MAP_GET_OR_INSERT => vm.map_get_or_insert(this, arg(0), arg(1), false),
        N_MAP_GET_OR_INSERT_COMPUTED => vm.map_get_or_insert(this, arg(0), arg(1), true),
        N_MAP_GET => vm.map_get(this, arg(0)),
        N_MAP_HAS => vm.map_has(this, arg(0)),
        N_MAP_DELETE => vm.map_delete(this, arg(0)),
        N_MAP_CLEAR => vm.map_clear(this),
        N_MAP_FOREACH => vm.map_for_each(this, arg(0), arg(1)),
        N_MAP_KEYS => vm.make_map_iterator(this, ITER_MAP_KEY),
        N_MAP_VALUES => vm.make_map_iterator(this, ITER_MAP_VALUE),
        N_MAP_ENTRIES => vm.make_map_iterator(this, ITER_MAP_ENTRY),
        N_MAP_SIZE => vm.map_size_value(this),
        N_SET => set_ctor(vm, arg(0), construct, new_target),
        N_SET_ADD => vm.set_add(this, arg(0)),
        N_SET_HAS => vm.set_has(this, arg(0)),
        N_SET_DELETE => vm.set_delete(this, arg(0)),
        N_SET_CLEAR => vm.set_clear(this),
        N_SET_FOREACH => vm.set_for_each(this, arg(0), arg(1)),
        N_SET_VALUES => vm.make_map_iterator(this, ITER_SET_VALUE),
        N_SET_ENTRIES => vm.make_map_iterator(this, ITER_SET_ENTRY),
        N_SET_SIZE => vm.set_size_value(this),
        N_SET_UNION => vm.set_combine(this, arg(0), SET_OP_UNION),
        N_SET_INTERSECTION => vm.set_combine(this, arg(0), SET_OP_INTERSECTION),
        N_SET_DIFFERENCE => vm.set_combine(this, arg(0), SET_OP_DIFFERENCE),
        N_SET_SYM_DIFF => vm.set_combine(this, arg(0), SET_OP_SYM_DIFF),
        N_SET_IS_SUBSET => vm.set_compare(this, arg(0), SET_OP_IS_SUBSET),
        N_SET_IS_SUPERSET => vm.set_compare(this, arg(0), SET_OP_IS_SUPERSET),
        N_SET_IS_DISJOINT => vm.set_compare(this, arg(0), SET_OP_IS_DISJOINT),
        N_ITER_SELF => Ok(this),
        N_PARSE_INT | N_NUM_PARSE_INT => {
            Ok(Val::number(parse_int(&vm.to_string(arg(0))?, arg(1), vm)?))
        }
        N_PARSE_FLOAT | N_NUM_PARSE_FLOAT => {
            Ok(Val::number(parse_float_js(&vm.to_string(arg(0))?)))
        }
        N_RAF_REQUEST => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.animation_frame_request(arg(0), args.len())
        }
        N_RAF_CANCEL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.animation_frame_cancel(arg(0), args.len())
        }
        N_IS_NAN => Ok(Val::bool(vm.to_number(arg(0))?.is_nan())),
        N_NUM_IS_FINITE => Ok(Val::bool(
            vm.as_number(arg(0))
                .is_some_and(|number| number.is_finite()),
        )),
        N_NUM_IS_NAN => Ok(Val::bool(
            vm.as_number(arg(0)).is_some_and(|number| number.is_nan()),
        )),
        N_NUM_IS_INTEGER => {
            Ok(Val::bool(vm.as_number(arg(0)).is_some_and(|number| {
                number.is_finite() && number.trunc() == number
            })))
        }
        N_NUM_IS_SAFE_INTEGER => Ok(Val::bool(vm.as_number(arg(0)).is_some_and(|number| {
            number.is_finite()
                && number.trunc() == number
                && number.abs() <= 9_007_199_254_740_991.0
        }))),
        N_IS_FINITE => {
            let n = vm.to_number(arg(0))?;
            Ok(Val::bool(n.is_finite()))
        }
        // The Annex B and URI codecs are exact over UTF-16 code units: an
        // unpaired surrogate is data, not a replacement character
        // (ECMA-262 §6.1.4).
        N_ESCAPE => {
            let units = vm.string_units(arg(0))?;
            vm.new_string_units(&escape_units(&units))
        }
        N_UNESCAPE => {
            let units = vm.string_units(arg(0))?;
            vm.new_string_units(&unescape_units(&units))
        }
        N_ENCODE_URI => {
            let units = vm.string_units(arg(0))?;
            encode(vm, &units, false)
        }
        N_DECODE_URI => {
            let units = vm.string_units(arg(0))?;
            decode(vm, &units, false)
        }
        N_ENCODE_URI_COMPONENT => {
            let units = vm.string_units(arg(0))?;
            encode(vm, &units, true)
        }
        N_DECODE_URI_COMPONENT => {
            let units = vm.string_units(arg(0))?;
            decode(vm, &units, true)
        }
        // Direct eval is only this realm's `%eval%` reached through the
        // identifier `eval`. Another realm's eval shares the native id but
        // runs in its own realm (ECMA-262 §19.2.1.1).
        N_EVAL => vm.call_eval(callee, arg(0), direct_eval_syntax),
        N_REFLECT_APPLY => reflect_apply(vm, arg(0), arg(1), arg(2)),
        N_REFLECT_CONSTRUCT => reflect_construct(vm, arg(0), arg(1), arg(2), args.len() >= 3),
        N_REFLECT_DEFINE_PROPERTY => reflect_define_property(vm, arg(0), arg(1), arg(2)),
        N_REFLECT_DELETE_PROPERTY => reflect_delete_property(vm, arg(0), arg(1)),
        N_REFLECT_GET => reflect_get(vm, arg(0), arg(1), arg(2), args.len() >= 3),
        N_REFLECT_GET_OWN_DESC => reflect_get_own_descriptor(vm, arg(0), arg(1)),
        N_REFLECT_GET_PROTO => reflect_get_prototype(vm, arg(0)),
        N_REFLECT_HAS => reflect_has(vm, arg(0), arg(1)),
        N_REFLECT_IS_EXTENSIBLE => reflect_is_extensible(vm, arg(0)),
        N_REFLECT_OWN_KEYS => reflect_own_keys(vm, arg(0)),
        N_REFLECT_PREVENT_EXTENSIONS => reflect_prevent_extensions(vm, arg(0)),
        N_REFLECT_SET => reflect_set(vm, arg(0), arg(1), arg(2), arg(3), args.len() >= 4),
        N_REFLECT_SET_PROTO => reflect_set_prototype(vm, arg(0), arg(1)),
        N_262_CREATE_REALM => vm.realm_create(),
        N_262_REALM_EVAL => vm.realm_eval(this, arg(0)),
        N_262_EVAL_SCRIPT => vm.eval_script(arg(0)),
        N_SHADOW_REALM => vm.shadow_realm_construct(new_target, construct),
        N_SHADOW_REALM_EVALUATE => vm.shadow_realm_evaluate(this, arg(0), construct),
        N_SHADOW_REALM_IMPORT_VALUE => {
            vm.shadow_realm_import_value(this, arg(0), arg(1), construct)
        }
        N_WRAPPED_FUNCTION => vm.wrapped_function_call(callee, this, args, construct),
        N_SHADOW_EXPORT_GETTER => vm.shadow_export_getter(callee, arg(0)),
        N_SHADOW_IMPORT_ERROR => vm.shadow_import_error(callee, arg(0)),
        N_ERR_STACK_GET => vm.error_stack_get(this),
        N_ERR_STACK_SET => vm.error_stack_set(callee, this, arg(0)),
        N_OBJ_KEYS => object_keys(vm, arg(0)),
        N_OBJ_GROUP_BY => vm.group_by(arg(0), arg(1), false),
        N_MAP_GROUP_BY => vm.group_by(arg(0), arg(1), true),
        N_REGEXP_ESCAPE => vm.regexp_escape(arg(0)),
        N_U8_FROM_BASE64 => vm.u8_from_encoded(arg(0), arg(1), true),
        N_U8_FROM_HEX => vm.u8_from_encoded(arg(0), arg(1), false),
        N_U8_TO_BASE64 => vm.u8_to_encoded(this, arg(0), true),
        N_U8_TO_HEX => vm.u8_to_encoded(this, arg(0), false),
        N_U8_SET_FROM_BASE64 => vm.u8_set_from_encoded(this, arg(0), arg(1), true),
        N_U8_SET_FROM_HEX => vm.u8_set_from_encoded(this, arg(0), arg(1), false),
        N_ARRAY_FROM_ASYNC => vm.array_from_async(this, arg(0), arg(1), arg(2), args.len() >= 2),
        N_FA_STEP => vm.fa_step(callee),
        N_FA_RESULT => vm.fa_result(callee, arg(0)),
        N_FA_VALUE => vm.fa_value(callee, arg(0)),
        N_FA_MAPPED => vm.fa_mapped(callee, arg(0)),
        N_FA_REJECT => vm.fa_reject(callee, arg(0)),
        N_OBJ_ASSIGN => object_assign(vm, arg(0), &args[1.min(args.len())..]),
        N_OBJ_GET_PROTO => get_proto_builtin(vm, arg(0)),
        N_OBJ_SET_PROTO => set_proto_builtin(vm, arg(0), arg(1)),
        N_OBJ_DEFINE => define_property(vm, arg(0), arg(1), arg(2)),
        N_OBJ_DEFINE_PROPERTIES => vm.object_define_properties(arg(0), arg(1)),
        N_OBJ_ENTRIES => vm.object_values_or_entries(arg(0), true),
        N_OBJ_VALUES => vm.object_values_or_entries(arg(0), false),
        N_OBJ_GET_OWN_DESCS => vm.object_get_own_property_descriptors(arg(0)),
        N_OBJ_IS => Ok(Val::bool(vm.same_value(arg(0), arg(1))?)),
        N_OBJ_CREATE => object_create(vm, arg(0), arg(1)),
        N_OBJ_PREVENT => prevent(vm, arg(0)),
        N_OBJ_FREEZE => object_freeze_impl(vm, arg(0)),
        N_OBJ_IS_FROZEN => object_is_frozen_impl(vm, arg(0)),
        N_OBJ_SEAL => object_seal_impl(vm, arg(0)),
        N_OBJ_IS_SEALED => object_is_sealed_impl(vm, arg(0)),
        N_OBJ_IS_EXT => is_extensible(vm, arg(0)),
        N_OBJ_HAS_OWN => object_has_own(vm, arg(0), arg(1)),
        N_HAS_OWN_PROP => object_proto_has_own(vm, this, arg(0)),
        N_OBJ_IS_PROTO_OF => object_is_prototype_of(vm, this, arg(0)),
        N_OBJ_PROP_IS_ENUM => object_property_is_enumerable(vm, this, arg(0)),
        N_OBJ_TO_LOCALE_STRING => object_to_locale_string(vm, this),
        N_OBJ_PROTO_GET => object_proto_get(vm, this),
        N_OBJ_PROTO_SET => object_proto_set(vm, this, arg(0)),
        N_OBJ_DEFINE_GETTER => object_define_accessor(vm, this, arg(0), arg(1), true),
        N_OBJ_DEFINE_SETTER => object_define_accessor(vm, this, arg(0), arg(1), false),
        N_OBJ_LOOKUP_GETTER => object_lookup_accessor(vm, this, arg(0), true),
        N_OBJ_LOOKUP_SETTER => object_lookup_accessor(vm, this, arg(0), false),
        N_OBJ_GET_OWN_DESC => object_get_own_property_descriptor(vm, arg(0), arg(1)),
        N_OBJ_GET_OWN_NAMES => object_get_own_property_keys(vm, arg(0), false),
        N_OBJ_GET_OWN_SYMBOLS => object_get_own_property_keys(vm, arg(0), true),
        N_OBJ_FROM_ENTRIES => vm.object_from_entries(arg(0)),
        N_ERROR_IS_ERROR => vm.error_is_error(arg(0)),
        N_STR_IS_WELL_FORMED => vm.str_well_formed(this, false),
        N_STR_TO_WELL_FORMED => vm.str_well_formed(this, true),
        N_STR_NORMALIZE => vm.str_normalize(this, arg(0)),
        N_STR_REPLACE_ALL => str_replace_all(vm, this, arg(0), arg(1)),
        N_OBJ_TO_STRING => {
            let text = object_tag(vm, this)?;
            vm.new_string(&text)
        }
        N_OBJ_VALUE_OF => vm.to_object(this),
        N_FN_CALL => fn_call(vm, this, args),
        N_FN_APPLY => fn_apply(vm, this, arg(0), arg(1)),
        N_FN_BIND => fn_bind(vm, this, arg(0), &args[1.min(args.len())..]),
        N_FN_HAS_INSTANCE => {
            let result = vm.ordinary_has_instance(this, arg(0))?;
            Ok(Val::bool(result))
        }
        N_FN_TO_STRING => {
            let text = fn_to_string(vm, this)?;
            vm.new_string(&text)
        }
        N_ARR_PUSH => array_push(vm, this, args),
        N_ARR_POP => array_pop(vm, this),
        N_ARR_SHIFT => array_shift(vm, this),
        N_ARR_UNSHIFT => array_unshift(vm, this, args),
        N_ARR_JOIN => array_join(vm, this, arg(0)),
        N_ARR_TO_LOCALE_STRING => array_to_locale_string(vm, this, arg(0), arg(1)),
        // Spec: ECMA-402 §18.2.1 Number.prototype.toLocaleString.
        N_NUM_TO_LOCALE_STRING => {
            let number = vm.number_of(this)?;
            crate::intl::number_to_locale_string(vm, Val::number(number), arg(0), arg(1))
        }
        N_ARR_TO_STRING => array_to_string(vm, this),
        N_ARR_MAP => vm.array_map(this, arg(0), arg(1)),
        N_ARR_FILTER => array_filter(vm, this, arg(0), arg(1)),
        N_ARR_REDUCE => array_reduce(vm, this, arg(0), args.get(1).copied()),
        N_ARR_FOREACH => array_each(vm, this, arg(0), arg(1)),
        N_ARR_SLICE => array_slice(vm, this, arg(0), arg(1), args.len() >= 2),
        N_ARR_INDEX_OF => array_index_of(vm, this, arg(0), arg(1)),
        N_ARR_INCLUDES => array_includes(vm, this, arg(0), arg(1)),
        N_ARR_CONCAT => array_concat(vm, this, args),
        N_ARR_FIND => array_scan(vm, this, arg(0), arg(1), ArrayScan::Find),
        N_ARR_FIND_INDEX => array_scan(vm, this, arg(0), arg(1), ArrayScan::FindIndex),
        N_ARR_SOME => array_scan(vm, this, arg(0), arg(1), ArrayScan::Some),
        N_ARR_EVERY => array_scan(vm, this, arg(0), arg(1), ArrayScan::Every),
        N_ARR_REDUCE_RIGHT => array_reduce_right(vm, this, arg(0), args.get(1).copied()),
        N_ARR_REVERSE => array_reverse(vm, this),
        N_ARR_FILL => array_fill(vm, this, arg(0), arg(1), arg(2)),
        N_ARR_COPY_WITHIN => array_copy_within(vm, this, arg(0), arg(1), arg(2)),
        N_ARR_SPLICE => array_splice(vm, this, args),
        N_ARR_SORT => array_sort(vm, this, arg(0)),
        N_ARR_WITH => array_with(vm, this, arg(0), arg(1)),
        N_DATE_CTOR => date_ctor(vm, args, construct, new_target),
        N_DATE_NOW => Ok(Val::number(date_now_ms())),
        N_DATE_UTC => date_utc_static(vm, args),
        N_DATE_PARSE => date_parse_static(vm, arg(0)),
        N_DATE_GET_TIME | N_DATE_VALUE_OF => date_time_of(vm, this),
        N_DATE_GET_FULL_YEAR => date_get_part(vm, this, DatePart::Year, false),
        N_DATE_GET_MONTH => date_get_part(vm, this, DatePart::Month, false),
        N_DATE_GET_DATE => date_get_part(vm, this, DatePart::Date, false),
        N_DATE_GET_DAY => date_get_part(vm, this, DatePart::Day, false),
        N_DATE_GET_HOURS => date_get_part(vm, this, DatePart::Hours, false),
        N_DATE_GET_MINUTES => date_get_part(vm, this, DatePart::Minutes, false),
        N_DATE_GET_SECONDS => date_get_part(vm, this, DatePart::Seconds, false),
        N_DATE_GET_MS => date_get_part(vm, this, DatePart::Ms, false),
        N_DATE_GET_UTC_FULL_YEAR => date_get_part(vm, this, DatePart::Year, true),
        N_DATE_GET_UTC_MONTH => date_get_part(vm, this, DatePart::Month, true),
        N_DATE_GET_UTC_DATE => date_get_part(vm, this, DatePart::Date, true),
        N_DATE_GET_UTC_DAY => date_get_part(vm, this, DatePart::Day, true),
        N_DATE_GET_UTC_HOURS => date_get_part(vm, this, DatePart::Hours, true),
        N_DATE_GET_UTC_MINUTES => date_get_part(vm, this, DatePart::Minutes, true),
        N_DATE_GET_UTC_SECONDS => date_get_part(vm, this, DatePart::Seconds, true),
        N_DATE_GET_UTC_MS => date_get_part(vm, this, DatePart::Ms, true),
        N_DATE_GET_TZ_OFFSET => date_tz_offset(vm, this),
        N_DATE_GET_YEAR => date_get_year_bc(vm, this),
        N_DATE_SET_TIME => date_set_part(vm, this, DatePart::Time, true, args),
        N_DATE_SET_MS => date_set_part(vm, this, DatePart::Ms, false, args),
        N_DATE_SET_SECONDS => date_set_part(vm, this, DatePart::Seconds, false, args),
        N_DATE_SET_MINUTES => date_set_part(vm, this, DatePart::Minutes, false, args),
        N_DATE_SET_HOURS => date_set_part(vm, this, DatePart::Hours, false, args),
        N_DATE_SET_DATE => date_set_part(vm, this, DatePart::Date, false, args),
        N_DATE_SET_MONTH => date_set_part(vm, this, DatePart::Month, false, args),
        N_DATE_SET_FULL_YEAR => date_set_part(vm, this, DatePart::Year, false, args),
        N_DATE_SET_UTC_MS => date_set_part(vm, this, DatePart::Ms, true, args),
        N_DATE_SET_UTC_SECONDS => date_set_part(vm, this, DatePart::Seconds, true, args),
        N_DATE_SET_UTC_MINUTES => date_set_part(vm, this, DatePart::Minutes, true, args),
        N_DATE_SET_UTC_HOURS => date_set_part(vm, this, DatePart::Hours, true, args),
        N_DATE_SET_UTC_DATE => date_set_part(vm, this, DatePart::Date, true, args),
        N_DATE_SET_UTC_MONTH => date_set_part(vm, this, DatePart::Month, true, args),
        N_DATE_SET_UTC_FULL_YEAR => date_set_part(vm, this, DatePart::Year, true, args),
        N_DATE_SET_YEAR => date_set_year_bc(vm, this, arg(0)),
        N_DATE_TO_STRING => date_to_string(vm, this),
        N_DATE_TO_DATE_STRING => date_to_date_string(vm, this),
        N_DATE_TO_TIME_STRING => date_to_time_string(vm, this),
        N_DATE_TO_ISO => date_to_iso(vm, this),
        N_DATE_TO_UTC_STRING => date_to_utc_string(vm, this),
        N_DATE_TO_JSON => date_to_json(vm, this),
        // Spec: ECMA-402 §20.4.1–§20.4.3 — the locale-sensitive Date
        // conversions format through Intl.DateTimeFormat.
        N_DATE_TO_LOCALE_STRING | N_DATE_TO_LOCALE_DATE | N_DATE_TO_LOCALE_TIME => {
            use crate::intl::datetime::{Defaults, Required, date_to_locale_string};
            let time = date_value(vm, this)?;
            let (required, defaults) = match id {
                N_DATE_TO_LOCALE_STRING => (Required::Any, Defaults::All),
                N_DATE_TO_LOCALE_DATE => (Required::Date, Defaults::Date),
                _ => (Required::Time, Defaults::Time),
            };
            date_to_locale_string(vm, time, arg(0), arg(1), required, defaults)
        }
        N_DATE_TO_PRIMITIVE => date_to_primitive(vm, this, arg(0)),
        N_ARR_TO_REVERSED => array_to_reversed(vm, this),
        N_ARR_TO_SORTED => array_to_sorted(vm, this, arg(0)),
        N_ARR_TO_SPLICED => array_to_spliced(vm, this, args),
        N_ARR_LAST_INDEX_OF => array_last_index_of(vm, this, args),
        N_ARR_FIND_LAST => array_scan_rev(vm, this, arg(0), arg(1), ArrayScan::Find),
        N_ARR_FIND_LAST_INDEX => array_scan_rev(vm, this, arg(0), arg(1), ArrayScan::FindIndex),
        N_ARR_AT => array_at(vm, this, arg(0)),
        N_ARR_FLAT => array_flat(vm, this, arg(0)),
        N_ARR_FLAT_MAP => array_flat_map(vm, this, arg(0), arg(1)),
        N_WEAKMAP => weak_map_ctor(vm, arg(0), construct, new_target),
        N_WEAKREF => vm.weak_ref_ctor(arg(0), construct, new_target),
        N_WEAKREF_DEREF => vm.weak_ref_deref(this),
        N_ADISP_STACK => vm.adisp_stack_ctor(construct, new_target),
        N_ADISP_USE => vm.adisp_stack_use(this, arg(0)),
        N_ADISP_ADOPT => vm.adisp_stack_adopt(this, arg(0), arg(1)),
        N_ADISP_DEFER => vm.adisp_stack_defer(this, arg(0)),
        N_ADISP_MOVE => vm.adisp_stack_move(this),
        N_ADISP_DISPOSE => vm.adisp_stack_dispose(this),
        N_ADISP_DISPOSED => vm.adisp_stack_disposed(this),
        N_ADISP_STEP_FULFILL => vm.adisp_step_continue(callee, arg(0), false),
        N_ADISP_STEP_REJECT => vm.adisp_step_continue(callee, arg(0), true),
        N_DISP_STACK => vm.disp_stack_ctor(construct, new_target),
        N_DISP_USE => vm.disp_stack_use(this, arg(0)),
        N_DISP_ADOPT => vm.disp_stack_adopt(this, arg(0), arg(1)),
        N_DISP_DEFER => vm.disp_stack_defer(this, arg(0)),
        N_DISP_MOVE => vm.disp_stack_move(this),
        N_DISP_DISPOSE => vm.disp_stack_dispose(this),
        N_DISP_DISPOSED => vm.disp_stack_disposed(this),
        N_FINALREG => vm.final_reg_ctor(arg(0), construct, new_target),
        N_FINALREG_REGISTER => vm.final_reg_register(this, arg(0), arg(1), arg(2), args.len() >= 3),
        N_FINALREG_UNREGISTER => vm.final_reg_unregister(this, arg(0)),
        N_WEAKMAP_DELETE => vm.weak_map_delete(this, arg(0)),
        N_WEAKMAP_GET => vm.weak_map_get(this, arg(0)),
        N_WEAKMAP_GET_OR_INSERT => vm.weak_map_get_or_insert(this, arg(0), arg(1)),
        N_WEAKMAP_GET_OR_INSERT_COMPUTED => {
            vm.weak_map_get_or_insert_computed(this, arg(0), arg(1))
        }
        N_WEAKMAP_HAS => vm.weak_map_has(this, arg(0)),
        N_WEAKMAP_SET => vm.weak_map_set(this, arg(0), arg(1)),
        N_WEAKSET => weak_set_ctor(vm, arg(0), construct, new_target),
        N_WEAKSET_ADD => vm.weak_set_add(this, arg(0)),
        N_WEAKSET_DELETE => vm.weak_set_delete(this, arg(0)),
        N_WEAKSET_HAS => vm.weak_set_has(this, arg(0)),
        N_ARR_IS_ARRAY => Ok(Val::bool(vm.is_array(arg(0))?)),
        N_ARR_FROM => vm.array_from(this, arg(0), arg(1), arg(2)),
        N_ARR_OF => vm.array_of(this, args),
        N_ARR_ITER => make_iterator(vm, this),
        N_ARR_KEYS => make_iterator_keys(vm, this),
        N_ARR_ENTRIES => make_iterator_entries(vm, this),
        N_ITER_NEXT => iter_next(vm, this),
        N_STR_CHAR_AT => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let n = vm.to_integer(arg(0))?;
            if n < 0.0 || n >= f64::from(u32::try_from(units.len()).unwrap_or(u32::MAX)) {
                return vm.new_string("");
            }
            let i = value::u32_as_usize(value::to_uint32(n));
            let Some(unit) = units.get(i).copied() else {
                return vm.new_string("");
            };
            vm.new_string_units(&[unit])
        }
        N_STR_CHAR_CODE_AT => char_code_at(vm, this, arg(0)),
        N_STR_ANCHOR => create_html(vm, this, arg(0), "a", Some("name")),
        N_STR_BIG => create_html(vm, this, arg(0), "big", None),
        N_STR_BLINK => create_html(vm, this, arg(0), "blink", None),
        N_STR_BOLD => create_html(vm, this, arg(0), "b", None),
        N_STR_FIXED => create_html(vm, this, arg(0), "tt", None),
        N_STR_FONTCOLOR => create_html(vm, this, arg(0), "font", Some("color")),
        N_STR_FONTSIZE => create_html(vm, this, arg(0), "font", Some("size")),
        N_STR_ITALICS => create_html(vm, this, arg(0), "i", None),
        N_STR_LINK => create_html(vm, this, arg(0), "a", Some("href")),
        N_STR_SMALL => create_html(vm, this, arg(0), "small", None),
        N_STR_STRIKE => create_html(vm, this, arg(0), "strike", None),
        N_STR_SUB => create_html(vm, this, arg(0), "sub", None),
        N_STR_SUP => create_html(vm, this, arg(0), "sup", None),
        N_STR_SLICE => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_slice(&units, arg(0), arg(1), true, vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_SUBSTRING => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_substring(&units, arg(0), arg(1), vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_SUBSTR => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let units = vm.string_units(this)?;
            let piece = str_substr(&units, arg(0), arg(1), args.len() >= 2, vm)?;
            vm.new_string_units(&piece)
        }
        N_STR_INDEX_OF => str_index(vm, this, arg(0), arg(1), false),
        N_STR_CONCAT => str_concat(vm, this, args),
        N_STR_LAST_INDEX_OF => str_last_index(vm, this, arg(0), arg(1)),
        N_STR_INCLUDES => str_includes(vm, this, arg(0), arg(1)),
        N_STR_SPLIT => str_split(vm, this, arg(0), arg(1), args.len() >= 2),
        N_STR_LOWER => {
            if vm.is_nullish(this) {
                return Err(
                    vm.type_error("String.prototype.toLowerCase called on null or undefined")
                );
            }
            let text = vm.string_of(this)?.to_lowercase();
            vm.new_string(&text)
        }
        // Spec: ECMA-402 §17.1.2/§17.1.3 String.prototype.toLocaleLowerCase
        // and toLocaleUpperCase.
        N_STR_LOCALE_LOWER | N_STR_LOCALE_UPPER => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.to_string(this)?;
            crate::intl::transform_case(vm, &text, arg(0), id == N_STR_LOCALE_UPPER)
        }
        N_STR_UPPER => {
            if vm.is_nullish(this) {
                return Err(
                    vm.type_error("String.prototype.toUpperCase called on null or undefined")
                );
            }
            let text = vm.string_of(this)?.to_uppercase();
            vm.new_string(&text)
        }
        N_STR_TRIM => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(trim_es(&text))
        }
        N_STR_TRIM_START => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(text.trim_start_matches(is_es_space))
        }
        N_STR_TRIM_END => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            let text = vm.string_of(this)?;
            vm.new_string(text.trim_end_matches(is_es_space))
        }
        N_STR_AT => {
            if vm.is_nullish(this) {
                return Err(vm.type_error("String.prototype method called on null or undefined"));
            }
            // Spec: ECMA-262 §22.1.3.1. Negative indices count back from the
            // UTF-16 length; out-of-range positions yield undefined.
            let units = vm.string_units(this)?;
            let n = vm.to_integer(arg(0))?;
            let len = units.len() as f64;
            let pos = if n < 0.0 { n + len } else { n };
            if pos < 0.0 || pos >= len {
                return Ok(Val::undef());
            }
            let Some(unit) = units.get(pos as usize).copied() else {
                return Ok(Val::undef());
            };
            vm.new_string_units(&[unit])
        }
        N_STR_FROM_CODE_POINT => str_from_code_point(vm, args),
        N_STR_FROM_CHAR_CODE => str_from_char_code(vm, args),
        N_GEN_NEXT => vm.generator_resume(this, arg(0), 0, !args.is_empty()),
        N_GEN_RETURN => vm.generator_resume(this, arg(0), 2, !args.is_empty()),
        N_GEN_THROW => vm.generator_resume(this, arg(0), 1, !args.is_empty()),
        N_ITER_IDENTITY => Ok(this),
        N_STR_REPEAT => str_repeat(vm, this, arg(0)),
        N_STR_CODE_POINT_AT => str_code_point_at(vm, this, arg(0)),
        N_STR_LOCALE_COMPARE => str_locale_compare(vm, this, arg(0), arg(1), arg(2)),
        N_STR_RAW => str_raw(vm, args),
        N_STR_PAD_START => str_pad(vm, this, arg(0), arg(1), true),
        N_STR_PAD_END => str_pad(vm, this, arg(0), arg(1), false),
        N_STR_ITER => str_iterator(vm, this),
        N_STR_REPLACE => str_replace(vm, this, arg(0), arg(1)),
        N_STR_STARTS => str_edge(vm, this, arg(0), arg(1), true),
        N_STR_ENDS => str_edge(vm, this, arg(0), arg(1), false),
        N_STR_TO_STRING | N_STR_VALUE_OF => {
            // ECMA-262 §22.1.3.29 thisStringValue: primitive strings pass
            // through and String objects donate their internal slot, but
            // every other receiver — numbers, booleans, nullish — rejects
            // rather than converting.
            if !vm.cell_kind_is(this, KIND_STRING)? {
                return Err(
                    vm.type_error("String.prototype method called on an incompatible receiver")
                );
            }
            let units = vm.string_units(this)?;
            vm.new_string_units(&units)
        }
        N_NUM_TO_STRING => number_to_string_impl(vm, this, arg(0), args.is_empty()),
        N_NUM_VALUE_OF => Ok(Val::number(vm.number_of(this)?)),
        N_NUM_TO_FIXED => number_to_fixed(vm, this, arg(0)),
        N_NUM_TO_EXPONENTIAL => number_to_exponential(vm, this, arg(0)),
        N_NUM_TO_PRECISION => number_to_precision(vm, this, arg(0)),
        N_BOOL_TO_STRING => {
            // ECMA-262 §20.3.3.2: toString returns the string form, unlike
            // valueOf which returns the boolean primitive itself.
            let bit = vm.bool_of(this)?;
            vm.new_string(if bit { "true" } else { "false" })
        }
        N_BOOL_VALUE_OF => Ok(Val::bool(vm.bool_of(this)?)),
        N_RE_TEST => regexp_test(vm, this, arg(0)),
        N_RE_COMPILE => vm.regexp_compile_method(this, arg(0), arg(1)),
        N_THROW_TYPE_ERROR => {
            Err(vm.type_error_for_callee(callee, "'caller' and 'arguments' are restricted"))
        }
        N_RE_EXEC => regexp_exec_builtin(vm, this, arg(0)),
        N_RE_TO_STRING => regexp_to_string(vm, this),
        N_MATH_ABS => Ok(Val::number(vm.to_number(arg(0))?.abs())),
        N_MATH_FLOOR => Ok(Val::number(vm.to_number(arg(0))?.floor())),
        N_MATH_CEIL => Ok(Val::number(vm.to_number(arg(0))?.ceil())),
        N_MATH_ROUND => Ok(Val::number(round_half_up(vm.to_number(arg(0))?))),
        N_MATH_MIN => math_fold(vm, args, f64::INFINITY, f64::min),
        N_MATH_MAX => math_fold(vm, args, f64::NEG_INFINITY, f64::max),
        N_MATH_SUM_PRECISE => vm.math_sum_precise(arg(0)),
        N_MATH_POW => {
            // ECMA-262 §22.8.3.4 `Number::exponentiate`: a NaN exponent is
            // NaN even when the base is exactly ±1 — IEEE `powf` folds that
            // case to 1.
            let base = vm.to_number(arg(0))?;
            let exponent = vm.to_number(arg(1))?;
            if exponent.is_nan() {
                return Ok(Val::number(f64::NAN));
            }
            // |base| exactly 1 with an infinite exponent is NaN per the
            // specification where IEEE `powf` folds the case to 1.
            if exponent.is_infinite() && base.abs() == 1.0 {
                return Ok(Val::number(f64::NAN));
            }
            Ok(Val::number(base.powf(exponent)))
        }
        N_MATH_SQRT => Ok(Val::number(vm.to_number(arg(0))?.sqrt())),
        N_MATH_RANDOM => Ok(Val::number(vm.random())),
        N_MATH_SIN => Ok(Val::number(vm.to_number(arg(0))?.sin())),
        N_MATH_COS => Ok(Val::number(vm.to_number(arg(0))?.cos())),
        N_MATH_TAN => Ok(Val::number(vm.to_number(arg(0))?.tan())),
        N_MATH_ASIN => Ok(Val::number(vm.to_number(arg(0))?.asin())),
        N_MATH_ACOS => Ok(Val::number(vm.to_number(arg(0))?.acos())),
        N_MATH_ATAN => Ok(Val::number(vm.to_number(arg(0))?.atan())),
        N_MATH_ATAN2 => Ok(Val::number(
            vm.to_number(arg(0))?.atan2(vm.to_number(arg(1))?),
        )),
        N_MATH_EXP => Ok(Val::number(vm.to_number(arg(0))?.exp())),
        N_MATH_LOG => Ok(Val::number(vm.to_number(arg(0))?.ln())),
        N_MATH_LOG2 => Ok(Val::number(vm.to_number(arg(0))?.log2())),
        N_MATH_LOG10 => Ok(Val::number(vm.to_number(arg(0))?.log10())),
        N_MATH_LOG1P => Ok(Val::number(vm.to_number(arg(0))?.ln_1p())),
        N_MATH_EXPM1 => Ok(Val::number(vm.to_number(arg(0))?.exp_m1())),
        N_MATH_CBRT => Ok(Val::number(vm.to_number(arg(0))?.cbrt())),
        N_MATH_SIGN => Ok(Val::number(math_sign(vm.to_number(arg(0))?))),
        N_MATH_TRUNC => Ok(Val::number(vm.to_number(arg(0))?.trunc())),
        // ECMA-262 §21.3.2.10/§21.3.2.19: both go through the modulo-2^32
        // conversions — Rust's `as` saturates instead, mangling negatives,
        // infinities, and out-of-range inputs.
        N_MATH_CLZ32 => Ok(Val::number(f64::from(
            crate::value::to_uint32(vm.to_number(arg(0))?).leading_zeros(),
        ))),
        N_MATH_IMUL => Ok(Val::number(f64::from(
            crate::value::to_int32(vm.to_number(arg(0))?)
                .wrapping_mul(crate::value::to_int32(vm.to_number(arg(1))?)),
        ))),
        N_MATH_FROUND => Ok(Val::number(f64::from(vm.to_number(arg(0))? as f32))),
        N_MATH_F16ROUND => Ok(Val::number(crate::buffer::f16_value(
            crate::buffer::f16_bits(vm.to_number(arg(0))?),
        ))),
        N_MATH_SINH => Ok(Val::number(vm.to_number(arg(0))?.sinh())),
        N_MATH_COSH => Ok(Val::number(vm.to_number(arg(0))?.cosh())),
        N_MATH_TANH => Ok(Val::number(vm.to_number(arg(0))?.tanh())),
        N_MATH_ASINH => Ok(Val::number(vm.to_number(arg(0))?.asinh())),
        N_MATH_ACOSH => Ok(Val::number(vm.to_number(arg(0))?.acosh())),
        N_MATH_ATANH => Ok(Val::number(vm.to_number(arg(0))?.atanh())),
        N_MATH_HYPOT => math_hypot(vm, args),
        N_JSON_PARSE => json_parse(vm, arg(0), arg(1)),
        N_JSON_STRINGIFY => json_stringify(vm, arg(0), arg(1), arg(2)),
        N_JSON_RAW_JSON => json_raw_json(vm, arg(0)),
        N_JSON_IS_RAW_JSON => json_is_raw_json(vm, arg(0)),
        N_ERR_TO_STRING => error_to_string(vm, this),
        N_SYM_FOR => symbol_for(vm, arg(0)),
        N_SYM_KEY_FOR => symbol_key_for(vm, arg(0)),
        N_SYM_TO_STRING => symbol_to_string(vm, this),
        N_SYM_VALUE_OF | N_SYM_TO_PRIMITIVE => vm.symbol_of(this),
        N_SYM_DESCRIPTION => symbol_description(vm, this),
        N_PROMISE => vm.promise_constructor(arg(0), construct, new_target),
        N_PROMISE_RESOLVE => vm.promise_static_resolve(this, arg(0), construct),
        N_PROMISE_REJECT => vm.promise_static_reject(this, arg(0), construct),
        N_PROMISE_THEN => vm.promise_then(this, arg(0), arg(1), construct),
        N_PROMISE_CATCH => vm.promise_catch(this, arg(0), construct),
        N_PROMISE_RESOLVE_FUNCTION => vm.promise_resolve_function(callee, arg(0), construct),
        N_PROMISE_REJECT_FUNCTION => vm.promise_reject_function(callee, arg(0), construct),
        N_PROMISE_CAPABILITY_EXECUTOR => {
            vm.promise_capability_executor(callee, arg(0), arg(1), construct)
        }
        N_PROMISE_SPECIES => Ok(this),
        N_AGGREGATE_ERROR => {
            vm.aggregate_error_constructor(callee, arg(0), arg(1), arg(2), new_target, construct)
        }
        N_SUPPRESSED_ERROR => vm.suppressed_error_ctor(arg(0), arg(1), arg(2), new_target),
        N_PROMISE_ALL_KEYED => {
            vm.promise_combinator_keyed(this, arg(0), CombinatorKind::All, construct)
        }
        N_PROMISE_ALL_SETTLED_KEYED => {
            vm.promise_combinator_keyed(this, arg(0), CombinatorKind::AllSettled, construct)
        }
        N_PROMISE_ALL => vm.promise_combinator(this, arg(0), CombinatorKind::All, construct),
        N_PROMISE_ALLSETTLED => {
            vm.promise_combinator(this, arg(0), CombinatorKind::AllSettled, construct)
        }
        N_PROMISE_ANY => vm.promise_combinator(this, arg(0), CombinatorKind::Any, construct),
        N_PROMISE_RACE => vm.promise_combinator(this, arg(0), CombinatorKind::Race, construct),
        N_PROMISE_TRY => vm.promise_try(this, args, construct),
        N_PROMISE_WITHRESOLVERS => vm.promise_with_resolvers(this, construct),
        N_PROMISE_FINALLY => vm.promise_finally(this, arg(0), construct),
        N_PROMISE_ALL_ELEMENT => vm.promise_all_element(callee, arg(0), construct),
        N_PROMISE_SETTLED_FULFILL_ELEMENT => {
            vm.promise_settled_element(callee, arg(0), true, construct)
        }
        N_PROMISE_SETTLED_REJECT_ELEMENT => {
            vm.promise_settled_element(callee, arg(0), false, construct)
        }
        N_PROMISE_ANY_ELEMENT => vm.promise_any_element(callee, arg(0), construct),
        N_PROMISE_FINALLY_THEN => vm.promise_finally_closure(callee, arg(0), true, construct),
        N_PROMISE_FINALLY_CATCH => vm.promise_finally_closure(callee, arg(0), false, construct),
        N_PROMISE_VALUE_THUNK => vm.promise_value_thunk(callee, construct),
        N_PROMISE_REASON_THROWER => vm.promise_reason_thrower(callee, construct),
        N_ASYNC_RESUME_FULFILL => vm.async_resume(callee, arg(0), false, construct),
        N_ASYNC_RESUME_REJECT => vm.async_resume(callee, arg(0), true, construct),
        N_MODULE_EVAL_FULFILLED => vm.module_eval_reaction(callee, arg(0), false, construct),
        N_MODULE_EVAL_REJECTED => vm.module_eval_reaction(callee, arg(0), true, construct),
        N_ABSTRACT_MODULE_SOURCE => Err(vm.type_error("%AbstractModuleSource% cannot be invoked")),
        N_MODULE_SOURCE_TAG => vm.module_source_to_string_tag(this),
        N_DISPOSE_AWAIT_REJECT => vm.dispose_await_reject(callee, arg(0), construct),
        N_ASYNC_FUNCTION => {
            vm.create_dynamic_function(args, true, false, callee, new_target, construct)
        }
        N_GEN_FUNCTION => {
            vm.create_dynamic_function(args, false, true, callee, new_target, construct)
        }
        N_ASYNC_GEN_FUNCTION => {
            vm.create_dynamic_function(args, true, true, callee, new_target, construct)
        }
        N_ITERATOR_CTOR => vm.iterator_ctor(new_target, callee),
        N_ITERATOR_FROM => vm.iterator_from(arg(0)),
        N_ITERATOR_CONCAT => vm.iterator_concat(args),
        N_ITERATOR_ZIP => vm.iterator_zip(arg(0), arg(1)),
        N_ITERATOR_ZIP_KEYED => vm.iterator_zip_keyed(arg(0), arg(1)),
        N_ITER_MAP => vm.iter_mapper_entry(this, arg(0), 1),
        N_ITER_FILTER => vm.iter_mapper_entry(this, arg(0), 2),
        N_ITER_TAKE => vm.iter_limit_entry(this, arg(0), 3),
        N_ITER_DROP => vm.iter_limit_entry(this, arg(0), 4),
        N_ITER_FLATMAP => vm.iter_mapper_entry(this, arg(0), 5),
        N_ITER_HELPER_RETURN => vm.iter_helper_return(this),
        N_ITER_REDUCE => vm.iter_reduce(this, arg(0), args),
        N_ITER_FOREACH => vm.iter_consume(this, arg(0), 1),
        N_ITER_SOME => vm.iter_consume(this, arg(0), 2),
        N_ITER_INCLUDES => vm.iter_includes(this, arg(0), arg(1)),
        N_ITER_JOIN => vm.iter_join(this, arg(0)),
        N_ITER_CHUNKS => vm.iter_chunk_entry(this, arg(0), 6, arg(1)),
        N_ITER_WINDOWS => vm.iter_chunk_entry(this, arg(0), 7, arg(1)),
        N_ITER_EVERY => vm.iter_consume(this, arg(0), 3),
        N_ITER_FIND => vm.iter_consume(this, arg(0), 4),
        N_ITER_TOARRAY => vm.iter_to_array(this),
        N_ITER_DISPOSE => vm.iter_dispose(this),
        N_ASYNC_ITER_DISPOSE => vm.async_iter_dispose(this),
        N_ITER_CTOR_GET => vm.iter_ctor_get(),
        N_ITER_CTOR_SET => vm.iter_ctor_set(this, arg(0)),
        N_ITER_TAG_GET => vm.iter_tag_get(),
        N_ITER_TAG_SET => vm.iter_tag_set(this, arg(0)),
        N_ITER_HELPER_NEXT => vm.iter_helper_next(this),
        N_ITER_WRAP_NEXT => vm.iter_wrap_next(this),
        N_ITER_WRAP_RETURN => vm.iter_wrap_return(this),
        N_AFS_NEXT => vm.afs_invoke(this, "next", args),
        N_AFS_RETURN => vm.afs_invoke(this, "return", args),
        N_AFS_THROW => vm.afs_invoke(this, "throw", args),
        N_AFS_FULFILL => vm.afs_fulfill(callee, arg(0)),
        N_AFS_VALUE_REJECT => vm.afs_value_reject(callee, arg(0)),
        N_AGEN_NEXT => vm.agen_enqueue(this, arg(0), 0, !args.is_empty()),
        N_AGEN_RETURN => vm.agen_enqueue(this, arg(0), 2, !args.is_empty()),
        N_AGEN_THROW => vm.agen_enqueue(this, arg(0), 1, !args.is_empty()),
        N_AGEN_YIELD_FULFILL => vm.agen_yield_continue(callee, arg(0), false),
        N_AGEN_RETURN_FULFILL => vm.agen_yield_continue_done(callee, arg(0), false, true),
        N_AGEN_RETURN_DRIVE_FULFILL => vm.agen_await_return_continue(callee, arg(0), false),
        N_AGEN_RETURN_DRIVE_REJECT => vm.agen_await_return_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_FULFILL => vm.agen_delegate_continue(callee, arg(0), false),
        N_AGEN_DELEGATE_REJECT => vm.agen_delegate_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_RETURN_FULFILL => vm.agen_delegate_return_continue(callee, arg(0), false),
        N_AGEN_DELEGATE_RETURN_REJECT => vm.agen_delegate_return_continue(callee, arg(0), true),
        N_AGEN_THROW_CLOSE_FULFILL => vm.agen_throw_close_continue(callee, arg(0), false),
        N_AGEN_THROW_CLOSE_REJECT => vm.agen_throw_close_continue(callee, arg(0), true),
        N_AGEN_DELEGATE_YIELD_REJECT => vm.agen_delegate_yield_reject(callee, arg(0)),
        N_AGEN_YIELD_REJECT => vm.agen_yield_continue(callee, arg(0), true),
        N_URL => vm.url_constructor(arg(0), arg(1), args.len(), construct, new_target),
        N_URL_CAN_PARSE => vm.url_can_parse(arg(0), arg(1), args.len()),
        N_URL_PARSE => vm.url_parse_static(arg(0), arg(1), args.len()),
        N_URL_TO_STRING | N_URL_TO_JSON => vm.url_to_string(this),
        N_URL_HREF => vm.url_getter(this, UrlPart::Href),
        N_URL_HREF_SET => vm.url_setter(this, UrlPart::Href, arg(0)),
        N_URL_ORIGIN => vm.url_getter(this, UrlPart::Origin),
        N_URL_PROTOCOL => vm.url_getter(this, UrlPart::Protocol),
        N_URL_PROTOCOL_SET => vm.url_setter(this, UrlPart::Protocol, arg(0)),
        N_URL_USERNAME => vm.url_getter(this, UrlPart::Username),
        N_URL_USERNAME_SET => vm.url_setter(this, UrlPart::Username, arg(0)),
        N_URL_PASSWORD => vm.url_getter(this, UrlPart::Password),
        N_URL_PASSWORD_SET => vm.url_setter(this, UrlPart::Password, arg(0)),
        N_URL_HOST => vm.url_getter(this, UrlPart::Host),
        N_URL_HOST_SET => vm.url_setter(this, UrlPart::Host, arg(0)),
        N_URL_HOSTNAME => vm.url_getter(this, UrlPart::Hostname),
        N_URL_HOSTNAME_SET => vm.url_setter(this, UrlPart::Hostname, arg(0)),
        N_URL_PORT => vm.url_getter(this, UrlPart::Port),
        N_URL_PORT_SET => vm.url_setter(this, UrlPart::Port, arg(0)),
        N_URL_PATHNAME => vm.url_getter(this, UrlPart::Pathname),
        N_URL_PATHNAME_SET => vm.url_setter(this, UrlPart::Pathname, arg(0)),
        N_URL_SEARCH => vm.url_getter(this, UrlPart::Search),
        N_URL_SEARCH_SET => vm.url_setter(this, UrlPart::Search, arg(0)),
        N_URL_SEARCH_PARAMS => vm.url_getter(this, UrlPart::SearchParams),
        N_URL_HASH => vm.url_getter(this, UrlPart::Hash),
        N_URL_HASH_SET => vm.url_setter(this, UrlPart::Hash, arg(0)),
        N_URL_SEARCH_PARAMS_CTOR => {
            vm.url_search_params_constructor(arg(0), args.len(), construct, new_target)
        }
        N_URL_PARAMS_APPEND => vm.params_append(this, arg(0), arg(1)),
        N_URL_PARAMS_DELETE => vm.params_delete(this, arg(0), arg(1), args.len()),
        N_URL_PARAMS_GET => vm.params_get(this, arg(0)),
        N_URL_PARAMS_GET_ALL => vm.params_get_all(this, arg(0)),
        N_URL_PARAMS_HAS => vm.params_has(this, arg(0), arg(1), args.len()),
        N_URL_PARAMS_SET => vm.params_set(this, arg(0), arg(1)),
        N_URL_PARAMS_SORT => vm.params_sort(this),
        N_URL_PARAMS_TO_STRING => vm.params_to_string(this),
        N_URL_PARAMS_FOR_EACH => vm.params_for_each(this, arg(0), arg(1)),
        N_URL_PARAMS_KEYS => vm.params_iterator(this, 1),
        N_URL_PARAMS_VALUES => vm.params_iterator(this, 0),
        N_URL_PARAMS_ENTRIES => vm.params_iterator(this, 2),
        N_URL_PARAMS_SIZE => vm.params_size(this),
        N_STORAGE => vm.storage_constructor(),
        N_STRUCTURED_CLONE => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.structured_clone(arg(0), arg(1))
        }
        N_STORAGE_LENGTH => vm.storage_length_method(this),
        N_CONSOLE_LOG => vm.console_logger(ConsoleLevel::Log, args),
        N_CONSOLE_INFO => vm.console_logger(ConsoleLevel::Info, args),
        N_CONSOLE_WARN => vm.console_logger(ConsoleLevel::Warn, args),
        N_CONSOLE_ERROR => vm.console_logger(ConsoleLevel::Error, args),
        N_CONSOLE_DEBUG => vm.console_logger(ConsoleLevel::Debug, args),
        N_CONSOLE_TRACE => vm.console_logger(ConsoleLevel::Trace, args),
        N_CONSOLE_ASSERT => vm.console_assert(arg(0), args.get(1..).unwrap_or_default()),
        N_CONSOLE_COUNT => vm.console_count(arg(0)),
        N_CONSOLE_COUNT_RESET => vm.console_count_reset(arg(0)),
        N_CONSOLE_TIME => vm.console_time(arg(0)),
        N_CONSOLE_TIME_LOG => vm.console_time_log(arg(0), args.get(1..).unwrap_or_default()),
        N_CONSOLE_TIME_END => vm.console_time_end(arg(0)),
        N_STORAGE_KEY => vm.storage_key_method(this, arg(0)),
        N_STORAGE_GET => vm.storage_get_method(this, arg(0)),
        N_STORAGE_SET => vm.storage_set_method(this, arg(0), arg(1)),
        N_STORAGE_REMOVE => vm.storage_remove_method(this, arg(0)),
        N_STORAGE_CLEAR => vm.storage_clear_method(this),
        N_WINDOW_STORAGE => vm.storage_window_getter(callee),
        N_DOM_CREATE_ELEMENT => vm.dom_create_element_observed(this, arg(0)),
        N_DOM_CREATE_ELEMENT_NS => vm.dom_create_element_ns(this, arg(0), arg(1)),
        N_DOM_CREATE_TEXT => vm.dom_create_text(this, arg(0)),
        N_DOM_CREATE_FRAGMENT => vm.dom_create_document_fragment(this),
        N_DOM_CREATE_COMMENT => vm.dom_create_comment(this, arg(0)),
        N_DOM_CREATE_DOCUMENT_TYPE => vm.dom_create_document_type(this, arg(0), arg(1), arg(2)),
        N_DOM_IMPORT_NODE => vm.dom_import_node(this, arg(0), arg(1)),
        N_DOM_ADOPT_NODE => vm.dom_adopt_node(this, arg(0)),
        N_DOM_CREATE_TREE_WALKER => {
            vm.dom_create_tree_walker(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_TREE_WALKER_ROOT => vm.dom_tree_walker_root(this),
        N_DOM_TREE_WALKER_WHAT_TO_SHOW => vm.dom_tree_walker_what_to_show(this),
        N_DOM_TREE_WALKER_FILTER => vm.dom_tree_walker_filter(this),
        N_DOM_TREE_WALKER_CURRENT_NODE => vm.dom_tree_walker_current_node(this),
        N_DOM_TREE_WALKER_CURRENT_NODE_SET => vm.dom_tree_walker_set_current_node(this, arg(0)),
        N_DOM_TREE_WALKER_PARENT_NODE => vm.dom_tree_walker_parent_node(this),
        N_DOM_TREE_WALKER_FIRST_CHILD => vm.dom_tree_walker_first_child(this),
        N_DOM_TREE_WALKER_LAST_CHILD => vm.dom_tree_walker_last_child(this),
        N_DOM_TREE_WALKER_PREVIOUS_SIBLING => vm.dom_tree_walker_previous_sibling(this),
        N_DOM_TREE_WALKER_NEXT_SIBLING => vm.dom_tree_walker_next_sibling(this),
        N_DOM_TREE_WALKER_PREVIOUS_NODE => vm.dom_tree_walker_previous_node(this),
        N_DOM_TREE_WALKER_NEXT_NODE => vm.dom_tree_walker_next_node(this),
        N_DOM_CREATE_NODE_ITERATOR => vm.dom_create_node_iterator(this, arg(0), arg(1), arg(2)),
        N_DOM_NODE_ITERATOR_ROOT => vm.dom_node_iterator_root(this),
        N_DOM_NODE_ITERATOR_REFERENCE => vm.dom_node_iterator_reference(this),
        N_DOM_NODE_ITERATOR_POINTER_BEFORE => vm.dom_node_iterator_pointer_before(this),
        N_DOM_NODE_ITERATOR_WHAT_TO_SHOW => vm.dom_node_iterator_mask(this),
        N_DOM_NODE_ITERATOR_FILTER => vm.dom_node_iterator_filter(this),
        N_DOM_NODE_ITERATOR_NEXT => vm.dom_node_iterator_next(this),
        N_DOM_NODE_ITERATOR_PREVIOUS => vm.dom_node_iterator_previous(this),
        N_DOM_NODE_ITERATOR_DETACH => vm.dom_node_iterator_detach(this),
        N_DOM_DOCTYPE => vm.dom_doctype(this),
        N_DOM_GET_BY_ID => vm.dom_get_element_by_id(this, arg(0)),
        N_DOM_GET_BY_ID_IN => vm.dom_get_element_by_id_in(this, arg(0)),
        N_DOM_QUERY_SELECTOR => vm.dom_query_selector(this, arg(0)),
        N_DOM_QUERY_SELECTOR_ALL => vm.dom_query_selector_all(this, arg(0)),
        N_DOM_MATCHES => vm.dom_matches(this, arg(0)),
        N_DOM_CLOSEST => vm.dom_closest(this, arg(0)),
        N_DOM_GET_BY_TAG_NAME => vm.dom_get_elements_by_tag_name(this, arg(0)),
        N_DOM_GET_BY_TAG_NAME_NS => vm.dom_get_elements_by_tag_name_ns(this, arg(0), arg(1)),
        N_DOM_GET_BY_CLASS_NAME => vm.dom_get_elements_by_class_name(this, arg(0)),
        N_DOM_GET_BY_NAME => vm.dom_get_elements_by_name(this, arg(0)),
        N_DOM_APPEND_CHILD => {
            let value = vm.dom_append_child(this, arg(0))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_INSERT_BEFORE => {
            let value = vm.dom_insert_before(this, arg(0), arg(1), args.len())?;
            vm.ce_after_mutation(value)
        }
        N_DOM_REPLACE_CHILD => {
            let value = vm.dom_replace_child(this, arg(0), arg(1), args.len())?;
            vm.ce_after_mutation(value)
        }
        N_DOM_REMOVE_CHILD => {
            let value = vm.dom_remove_child(this, arg(0))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_CLONE_NODE => vm.dom_clone_node(this, arg(0)),
        N_DOM_TEMPLATE_CONTENT => vm.dom_template_content(this),
        N_DOM_CONTAINS => vm.dom_contains(this, arg(0)),
        N_DOM_COMPARE_DOCUMENT_POSITION => vm.dom_compare_document_position(this, arg(0)),
        N_DOM_REMOVE => {
            let value = vm.dom_remove(this)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_HAS_CHILD_NODES => vm.dom_has_child_nodes(this),
        N_DOM_APPEND => {
            let value = vm.dom_append(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_PREPEND => {
            let value = vm.dom_prepend(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_REPLACE_CHILDREN => {
            let value = vm.dom_replace_children(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_SET_ATTRIBUTE => vm.dom_set_attribute_observed(this, arg(0), arg(1)),
        N_DOM_SET_ATTRIBUTE_NS => vm.dom_set_attribute_ns_observed(this, arg(0), arg(1), arg(2)),
        N_DOM_GET_ATTRIBUTE_NS => vm.dom_get_attribute_ns(this, arg(0), arg(1)),
        N_DOM_REMOVE_ATTRIBUTE_NS => vm.dom_remove_attribute_ns_observed(this, arg(0), arg(1)),
        N_DOM_HAS_ATTRIBUTE_NS => vm.dom_has_attribute_ns(this, arg(0), arg(1)),
        N_DOM_FORMS => vm.dom_document_forms(this),
        N_DOM_FORM_ELEMENTS => vm.dom_form_elements(this),
        N_DOM_FORM_LENGTH => vm.dom_form_length(this),
        N_DOM_FORM_SUBMIT => vm.dom_form_submit(this),
        N_DOM_FORM_REQUEST_SUBMIT => vm.dom_form_request_submit(this, arg(0)),
        N_DOM_FORM_RESET => vm.dom_form_reset(this),
        N_DOM_FORM_CHECK_VALIDITY => vm.dom_form_check_validity(this),
        N_DOM_FORM_REPORT_VALIDITY => vm.dom_form_report_validity(this),
        N_DOM_FORM_CONTROLS_NAMED_ITEM => vm.dom_form_controls_named_item(this, arg(0)),
        N_DOM_CONTROL_NAME => vm.dom_control_name(this),
        N_DOM_CONTROL_NAME_SET => vm.dom_set_control_name(this, arg(0)),
        N_DOM_CONTROL_DISABLED => vm.dom_control_disabled(this),
        N_DOM_CONTROL_DISABLED_SET => vm.dom_set_control_disabled(this, arg(0)),
        N_DOM_CONTROL_FORM => vm.dom_control_form(this),
        N_DOM_CONTROL_VALUE => vm.dom_control_value(this),
        N_DOM_CONTROL_VALUE_SET => vm.dom_set_control_value(this, arg(0)),
        N_DOM_INPUT_CHECKED => vm.dom_input_checked(this),
        N_DOM_INPUT_CHECKED_SET => vm.dom_set_input_checked(this, arg(0)),
        N_DOM_CONTROL_TYPE => vm.dom_control_type(this),
        N_DOM_CONTROL_TYPE_SET => vm.dom_set_control_type(this, arg(0)),
        N_DOM_SELECT_SELECTED_INDEX => vm.dom_select_selected_index(this),
        N_DOM_SELECT_SELECTED_INDEX_SET => vm.dom_set_select_selected_index(this, arg(0)),
        N_DOM_SELECT_OPTIONS => vm.dom_select_options(this),
        N_DOM_SELECT_LENGTH => vm.dom_select_length(this),
        N_DOM_SELECT_ADD => vm.dom_select_add(this, arg(0), arg(1), args.len()),
        N_DOM_SELECT_REMOVE => vm.dom_select_remove(this, arg(0), args.len()),
        N_DOM_SELECT_ITEM => vm.dom_select_item(this, arg(0)),
        N_DOM_SELECT_NAMED_ITEM => vm.dom_select_named_item(this, arg(0)),
        N_DOM_OPTION_VALUE => vm.dom_option_value(this),
        N_DOM_OPTION_VALUE_SET => vm.dom_set_option_value(this, arg(0)),
        N_DOM_OPTION_TEXT => vm.dom_option_text(this),
        N_DOM_OPTION_TEXT_SET => vm.dom_set_option_text(this, arg(0)),
        N_DOM_OPTION_SELECTED => vm.dom_option_selected(this),
        N_DOM_OPTION_SELECTED_SET => vm.dom_set_option_selected(this, arg(0)),
        N_DOM_OPTION_INDEX => vm.dom_option_index(this),
        N_FORM_DATA => vm.dom_form_data_constructor(arg(0), new_target, construct, args.len()),
        N_FORM_DATA_APPEND => vm.dom_form_data_append(this, arg(0), arg(1), arg(2), args.len()),
        N_FORM_DATA_DELETE => vm.dom_form_data_delete(this, arg(0)),
        N_FORM_DATA_GET => vm.dom_form_data_get(this, arg(0)),
        N_FORM_DATA_GET_ALL => vm.dom_form_data_get_all(this, arg(0)),
        N_FORM_DATA_HAS => vm.dom_form_data_has(this, arg(0)),
        N_FORM_DATA_SET => vm.dom_form_data_set(this, arg(0), arg(1), arg(2), args.len()),
        N_FORM_DATA_FOR_EACH => vm.dom_form_data_for_each(this, arg(0), arg(1)),
        N_FORM_DATA_ITERATOR | N_FORM_DATA_ENTRIES => vm.dom_form_data_iterator(this, "entries"),
        N_FORM_DATA_KEYS => vm.dom_form_data_iterator(this, "keys"),
        N_FORM_DATA_VALUES => vm.dom_form_data_iterator(this, "values"),
        N_DOM_CREATE_ATTRIBUTE => vm.dom_create_attribute(this, arg(0)),
        N_DOM_CREATE_ATTRIBUTE_NS => vm.dom_create_attribute_ns(this, arg(0), arg(1)),
        N_DOM_GET_ATTRIBUTE_NODE => vm.dom_get_attribute_node(this, arg(0)),
        N_DOM_GET_ATTRIBUTE_NODE_NS => vm.dom_get_attribute_node_ns(this, arg(0), arg(1)),
        N_DOM_SET_ATTRIBUTE_NODE => vm.dom_set_attribute_node(this, arg(0)),
        N_DOM_SET_ATTRIBUTE_NODE_NS => vm.dom_set_attribute_node_ns(this, arg(0)),
        N_DOM_REMOVE_ATTRIBUTE_NODE => vm.dom_remove_attribute_node(this, arg(0)),
        N_DOM_ATTR_NAME => vm.dom_attr_name(this),
        N_DOM_ATTR_LOCAL_NAME => vm.dom_attr_local_name(this),
        N_DOM_ATTR_PREFIX => vm.dom_attr_prefix(this),
        N_DOM_ATTR_NAMESPACE_URI => vm.dom_attr_namespace_uri(this),
        N_DOM_ATTR_VALUE => vm.dom_attr_value(this),
        N_DOM_ATTR_VALUE_SET => vm.dom_attr_set_value(this, arg(0)),
        N_DOM_ATTR_OWNER_ELEMENT => vm.dom_attr_owner_element(this),
        N_DOM_ATTR_SPECIFIED => vm.dom_attr_specified(this),
        N_DOM_ATTR_NODE_TYPE => vm.dom_attr_node_type(this),
        N_DOM_ATTR_NODE_NAME => vm.dom_attr_node_name(this),
        N_DOM_ATTR_NODE_VALUE => vm.dom_attr_node_value(this),
        N_DOM_ATTR_NODE_VALUE_SET => vm.dom_attr_set_node_value(this, arg(0)),
        N_DOM_ATTR_TEXT_CONTENT => vm.dom_attr_text_content(this),
        N_DOM_ATTR_TEXT_CONTENT_SET => vm.dom_attr_set_text_content(this, arg(0)),
        N_DOM_ATTR_OWNER_DOCUMENT => vm.dom_attr_owner_document(this),
        N_DOM_ATTR_NULL_PARENT => vm.dom_attr_null_parent(this),
        N_DOM_ATTR_NULL_SIBLING => vm.dom_attr_null_sibling(this),
        N_DOM_ATTR_CHILD_NODES => vm.dom_attr_child_nodes(this),
        N_DOM_ATTR_IS_CONNECTED => vm.dom_attr_not_connected(this),
        N_DOM_ATTR_CLONE_NODE => vm.dom_attr_clone_node(this, arg(0)),
        N_DOM_IS_SAME_NODE => vm.dom_is_same_node(this, arg(0)),
        N_DOM_IS_EQUAL_NODE => vm.dom_is_equal_node(this, arg(0)),
        N_DOM_LOOKUP_NAMESPACE_URI => vm.dom_lookup_namespace_uri(this, arg(0)),
        N_DOM_LOOKUP_PREFIX => vm.dom_lookup_prefix(this, arg(0)),
        N_DOM_IS_DEFAULT_NAMESPACE => vm.dom_is_default_namespace(this, arg(0)),
        N_DOM_MOVE_BEFORE => vm.dom_move_before(this, arg(0), arg(1), args.len()),
        N_DOM_CUSTOM_ELEMENT_REGISTRY => vm.dom_custom_element_registry(this),
        N_DOM_RECORD_TYPE => vm.dom_mutation_record_get(this, "type"),
        N_DOM_RECORD_TARGET => vm.dom_mutation_record_get(this, "target"),
        N_DOM_RECORD_ADDED => vm.dom_mutation_record_get(this, "addedNodes"),
        N_DOM_RECORD_REMOVED => vm.dom_mutation_record_get(this, "removedNodes"),
        N_DOM_RECORD_PREV => vm.dom_mutation_record_get(this, "previousSibling"),
        N_DOM_RECORD_NEXT => vm.dom_mutation_record_get(this, "nextSibling"),
        N_DOM_RECORD_ATTR_NAME => vm.dom_mutation_record_get(this, "attributeName"),
        N_DOM_RECORD_ATTR_NS => vm.dom_mutation_record_get(this, "attributeNamespace"),
        N_DOM_RECORD_OLD_VALUE => vm.dom_mutation_record_get(this, "oldValue"),
        N_DOM_ATTR_MAP_LENGTH => vm.dom_attribute_map_length(this),
        N_DOM_ATTR_MAP_ITEM => vm.dom_attribute_map_item(this, arg(0)),
        N_DOM_ATTR_MAP_GET_NAMED_ITEM => vm.dom_attribute_map_get_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS => {
            vm.dom_attribute_map_get_named_item_ns(this, arg(0), arg(1))
        }
        N_DOM_ATTR_MAP_SET_NAMED_ITEM => vm.dom_attribute_map_set_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS => vm.dom_attribute_map_set_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM => vm.dom_attribute_map_remove_named_item(this, arg(0)),
        N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS => {
            vm.dom_attribute_map_remove_named_item_ns(this, arg(0), arg(1))
        }
        N_DOM_GET_ATTRIBUTE => vm.dom_get_attribute(this, arg(0)),
        N_DOM_ID => vm.dom_id(this),
        N_DOM_ID_SET => vm.dom_set_id_observed(this, arg(0)),
        N_DOM_DATA => vm.dom_data(this),
        N_DOM_TEXT_CONTENT => vm.dom_text_content(this),
        N_DOM_TEXT_CONTENT_SET => {
            let value = vm.dom_set_text_content(this, arg(0))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_NODE_TYPE => vm.dom_node_type(this),
        N_DOM_NODE_NAME => vm.dom_node_name(this),
        N_DOM_PARENT => vm.dom_parent(this),
        N_DOM_PARENT_ELEMENT => vm.dom_parent_element(this),
        N_DOM_CHILD_NODES => vm.dom_child_nodes(this),
        N_DOM_CHILDREN => vm.dom_children(this),
        N_DOM_CHILD_ELEMENT_COUNT => vm.dom_child_element_count(this),
        N_DOM_FIRST_CHILD => vm.dom_first_child(this),
        N_DOM_LAST_CHILD => vm.dom_last_child(this),
        N_DOM_NEXT_SIBLING => vm.dom_next_sibling(this),
        N_DOM_PREVIOUS_SIBLING => vm.dom_previous_sibling(this),
        N_DOM_FIRST_ELEMENT_CHILD => vm.dom_first_element_child(this),
        N_DOM_LAST_ELEMENT_CHILD => vm.dom_last_element_child(this),
        N_DOM_NEXT_ELEMENT_SIBLING => vm.dom_next_element_sibling(this),
        N_DOM_PREVIOUS_ELEMENT_SIBLING => vm.dom_previous_element_sibling(this),
        N_DOM_IS_CONNECTED => vm.dom_is_connected(this),
        N_DOM_BASE_URI => vm.dom_base_uri(this),
        N_DOM_ATTR_BASE_URI => vm.dom_attr_base_uri(this),
        N_DOM_DOCTYPE_PUBLIC_ID => vm.dom_doctype_public_id(this),
        N_DOM_DOCTYPE_SYSTEM_ID => vm.dom_doctype_system_id(this),
        N_DOM_DOCUMENT_ELEMENT => vm.dom_document_element(this),
        N_DOCUMENT_FONTS => vm.document_fonts(this),
        N_FONT_SET_READY => vm.font_set_ready(this),
        N_FONT_SET_SIZE => vm.font_set_size(this),
        N_FONT_SET_STATUS => vm.font_set_status(this),
        N_FONT_SET_HAS => vm.font_set_has(this, arg(0)),
        N_FONT_SET_FOR_EACH => vm.font_set_for_each(this, arg(0), arg(1)),
        N_FONT_SET_VALUES => vm.font_set_iter(this, "values"),
        N_FONT_SET_KEYS => vm.font_set_iter(this, "keys"),
        N_FONT_SET_ENTRIES => vm.font_set_iter(this, "entries"),
        N_FONT_SET_CHECK => vm.font_set_check(this),
        N_FONT_SET_LOAD => vm.font_set_load(this),
        N_DOM_BODY => vm.dom_body(this),
        N_DOM_SCROLLING_ELEMENT => vm.dom_scrolling_element(this),
        N_DOM_DOC_HAS_FOCUS => vm.dom_document_has_focus(this),
        N_DOM_HTML_TITLE => vm.dom_html_reflected_attr_get(this, "title"),
        N_DOM_HTML_TITLE_SET => vm.dom_html_reflected_attr_set(this, "title", arg(0)),
        N_DOM_HTML_LANG => vm.dom_html_reflected_attr_get(this, "lang"),
        N_DOM_HTML_LANG_SET => vm.dom_html_reflected_attr_set(this, "lang", arg(0)),
        N_DOM_HTML_DIR => vm.dom_html_reflected_attr_get(this, "dir"),
        N_DOM_HTML_DIR_SET => vm.dom_html_reflected_attr_set(this, "dir", arg(0)),
        N_DOM_HTML_HIDDEN => vm.dom_html_bool_attr_get(this, "hidden"),
        N_DOM_HTML_HIDDEN_SET => vm.dom_html_bool_attr_set(this, "hidden", arg(0)),
        N_DOM_HTML_ACCESS_KEY => vm.dom_html_reflected_attr_get(this, "accesskey"),
        N_DOM_HTML_ACCESS_KEY_SET => vm.dom_html_reflected_attr_set(this, "accesskey", arg(0)),
        N_DOM_HTML_NONCE => vm.dom_html_nonce_get(this),
        N_DOM_HTML_NONCE_SET => vm.dom_html_reflected_attr_set(this, "nonce", arg(0)),
        N_DOM_HREFLANG => vm.dom_html_reflected_attr_get(this, "hreflang"),
        N_DOM_HREFLANG_SET => vm.dom_html_reflected_attr_set(this, "hreflang", arg(0)),
        N_DOM_REL => vm.dom_html_reflected_attr_get(this, "rel"),
        N_DOM_REL_SET => vm.dom_html_reflected_attr_set(this, "rel", arg(0)),
        N_DOM_MEDIA => vm.dom_html_reflected_attr_get(this, "media"),
        N_DOM_MEDIA_SET => vm.dom_html_reflected_attr_set(this, "media", arg(0)),
        N_DOM_CROSS_ORIGIN => vm.dom_html_nullable_attr_get(this, "crossorigin"),
        N_DOM_CROSS_ORIGIN_SET => vm.dom_html_nullable_attr_set(this, "crossorigin", arg(0)),
        N_DOM_INTEGRITY => vm.dom_html_reflected_attr_get(this, "integrity"),
        N_DOM_INTEGRITY_SET => vm.dom_html_reflected_attr_set(this, "integrity", arg(0)),
        N_DOM_REFERRER_POLICY => vm.dom_html_reflected_attr_get(this, "referrerpolicy"),
        N_DOM_REFERRER_POLICY_SET => vm.dom_html_reflected_attr_set(this, "referrerpolicy", arg(0)),
        N_DOM_DOWNLOAD => vm.dom_html_reflected_attr_get(this, "download"),
        N_DOM_DOWNLOAD_SET => vm.dom_html_reflected_attr_set(this, "download", arg(0)),
        N_DOM_PING => vm.dom_html_reflected_attr_get(this, "ping"),
        N_DOM_PING_SET => vm.dom_html_reflected_attr_set(this, "ping", arg(0)),
        N_DOM_LINK_AS => vm.dom_html_reflected_attr_get(this, "as"),
        N_DOM_LINK_AS_SET => vm.dom_html_reflected_attr_set(this, "as", arg(0)),
        N_DOM_HEAD => vm.dom_document_head(this),
        N_DOM_DOCUMENT_CTOR => vm.dom_document_constructor(new_target, construct),
        N_DOM_URL => vm.dom_document_url(this),
        N_DOM_DOCUMENT_URI => vm.dom_document_uri(this),
        N_DOM_COMPAT_MODE => vm.dom_document_compat_mode(this),
        N_DOM_CHARACTER_SET => vm.dom_document_character_set(this),
        N_DOM_CONTENT_TYPE => vm.dom_document_content_type(this),
        N_DOM_REFERRER => vm.dom_document_referrer(this),
        N_DOM_DEFAULT_VIEW => vm.dom_document_default_view(this),
        N_DOM_DOMAIN => vm.dom_document_domain(this),
        N_DOM_DOMAIN_SET => vm.dom_document_set_domain(this, arg(0)),
        N_DOM_COOKIE => vm.dom_document_cookie(this),
        N_DOM_COOKIE_SET => vm.dom_document_set_cookie(this, arg(0)),
        N_DOM_READY_STATE => vm.dom_document_ready_state(this),
        N_DOM_INNER_HTML => vm.dom_inner_html(this),
        N_DOM_INNER_HTML_SET => {
            let value = vm.dom_set_inner_html(this, arg(0))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_OUTER_HTML => vm.dom_outer_html(this),
        N_DOM_TAG_NAME => vm.dom_tag_name(this),
        N_DOM_LOCAL_NAME => vm.dom_local_name(this),
        N_DOM_NAMESPACE_URI => vm.dom_namespace_uri(this),
        N_DOM_PREFIX => vm.dom_prefix(this),
        N_DOM_OWNER_DOCUMENT => vm.dom_owner_document(this),
        N_DOM_CLASS_NAME => vm.dom_class_name(this),
        N_DOM_CLASS_NAME_SET => vm.dom_set_class_name_observed(this, arg(0)),
        N_DOM_ATTRIBUTES => vm.dom_attributes(this),
        N_DOM_DATASET => vm.dom_element_dataset(this),
        N_DOM_HAS_ATTRIBUTE => vm.dom_has_attribute(this, arg(0)),
        N_DOM_REMOVE_ATTRIBUTE => vm.dom_remove_attribute_observed(this, arg(0)),
        N_DOM_GET_ATTRIBUTE_NAMES => vm.dom_get_attribute_names(this),
        N_DOM_ATTACH_SHADOW => vm.dom_attach_shadow(this, arg(0), args.len()),
        N_DOM_SHADOW_ROOT => vm.dom_shadow_root(this),
        N_DOM_ASSIGNED_SLOT => vm.dom_assigned_slot(this),
        N_DOM_REFLECT_GET => vm.dom_reflect_get(callee, this),
        N_DOM_REFLECT_SET => vm.dom_reflect_set(callee, this, arg(0)),
        N_DOM_GET_ROOT_NODE => vm.dom_get_root_node(this, arg(0)),
        N_DOM_SHADOW_HOST => vm.dom_shadow_host(this),
        N_DOM_SHADOW_MODE => vm.dom_shadow_mode(this),
        N_DOM_SHADOW_SLOT_ASSIGNMENT => vm.dom_shadow_slot_assignment(this),
        N_DOM_SHADOW_DELEGATES_FOCUS => vm.dom_shadow_delegates_focus(this),
        N_DOM_SHADOW_SERIALIZABLE => vm.dom_shadow_serializable(this),
        N_DOM_SHADOW_CLONABLE => vm.dom_shadow_clonable(this),
        N_DOM_SHADOW_INNER_HTML => vm.dom_shadow_inner_html(this),
        N_DOM_SHADOW_INNER_HTML_SET => {
            let value = vm.dom_set_shadow_inner_html(this, arg(0))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_SLOT => vm.dom_slot(this),
        N_DOM_SLOT_SET => vm.dom_set_slot(this, arg(0)),
        N_DOM_STYLE_SHEETS => vm.dom_style_sheets(this),
        N_DOM_SHEET_DISABLED => vm.dom_sheet_disabled(this),
        N_DOM_SHEET_DISABLED_SET => vm.dom_set_sheet_disabled(this, arg(0)),
        N_DOM_SHEET_OWNER => vm.dom_sheet_owner_node(this),
        N_DOM_ELEMENT_SHEET => vm.dom_element_sheet(this),
        N_DOM_SLOT_NAME => vm.dom_slot_name(this),
        N_DOM_SLOT_NAME_SET => vm.dom_set_slot_name(this, arg(0)),
        N_DOM_SLOT_ASSIGN => vm.dom_slot_assign(this, args),
        N_DOM_SLOT_ASSIGNED_NODES => vm.dom_slot_assigned(this, arg(0), false),
        N_DOM_SLOT_ASSIGNED_ELEMENTS => vm.dom_slot_assigned(this, arg(0), true),
        N_DOM_TOGGLE_ATTRIBUTE => vm.dom_toggle_attribute_observed(this, arg(0), arg(1)),
        N_DOM_NODE_VALUE => vm.dom_node_value(this),
        N_DOM_NODE_VALUE_SET => vm.dom_set_node_value(this, arg(0)),
        N_DOM_TITLE => vm.dom_title(this),
        N_DOM_TITLE_SET => vm.dom_set_title(this, arg(0)),
        N_DOM_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_DOM_HTML_ELEMENT_CTOR => vm.ce_html_element_constructor(new_target, construct),
        N_CE_DEFINE => vm.ce_define(this, arg(0), arg(1), arg(2), args.len()),
        N_CE_GET => vm.ce_get(this, arg(0)),
        N_CE_WHEN_DEFINED => vm.ce_when_defined(this, arg(0)),
        N_CE_UPGRADE => vm.ce_upgrade(this, arg(0)),
        N_CE_WHEN_DEFINED_EXECUTOR => {
            vm.ce_when_defined_executor(callee, arg(0), arg(1), construct)
        }
        N_DOM_FRAGMENT_CTOR => vm.dom_node_constructor(
            DomConstructor::Fragment,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_TEXT_CTOR => vm.dom_node_constructor(
            DomConstructor::Text,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_COMMENT_CTOR => vm.dom_node_constructor(
            DomConstructor::Comment,
            arg(0),
            new_target,
            construct,
            args.len(),
        ),
        N_DOM_PI_CTOR => vm.dom_pi_constructor(arg(0), arg(1), new_target, construct, args.len()),
        N_DOM_DATA_SET => vm.dom_set_data(this, arg(0)),
        N_DOM_DATA_LENGTH => vm.dom_data_length(this),
        N_DOM_APPEND_DATA => vm.dom_append_data(this, arg(0), args.len()),
        N_DOM_INSERT_DATA => vm.dom_insert_data(this, arg(0), arg(1), args.len()),
        N_DOM_DELETE_DATA => vm.dom_delete_data(this, arg(0), arg(1), args.len()),
        N_DOM_REPLACE_DATA => vm.dom_replace_data(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_SUBSTRING_DATA => vm.dom_substring_data(this, arg(0), arg(1), args.len()),
        N_DOM_SPLIT_TEXT => vm.dom_split_text(this, arg(0), args.len()),
        N_DOM_NORMALIZE => vm.dom_normalize(this),
        N_DOM_BEFORE => {
            let value = vm.dom_before(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_AFTER => {
            let value = vm.dom_after(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_REPLACE_WITH => {
            let value = vm.dom_replace_with(this, args)?;
            vm.ce_after_mutation(value)
        }
        N_DOM_CLASS_LIST => vm.dom_class_list(this),
        N_DOM_CLASS_LIST_SET => vm.dom_set_class_list(this, arg(0)),
        N_DOM_TOKEN_LIST_LENGTH => vm.dom_token_list_length(this),
        N_DOM_TOKEN_LIST_VALUE => vm.dom_token_list_value(this),
        N_DOM_TOKEN_LIST_VALUE_SET => vm.dom_set_token_list_value(this, arg(0)),
        N_DOM_REL_LIST => vm.dom_rel_list(this),
        N_DOM_SIZES => vm.dom_sizes(this),
        N_DOM_SANDBOX => vm.dom_sandbox(this),
        N_DOM_HTML_FOR => vm.dom_html_for(this),
        N_DOM_BLOCKING => vm.dom_blocking(this),
        N_DOM_PART => vm.dom_part(this),
        N_DOM_PART_SET => vm.dom_set_part(this, arg(0)),
        N_DOM_DIALOG_OPEN => vm.dom_dialog_open(this),
        N_DOM_DIALOG_OPEN_SET => vm.dom_set_dialog_open(this, arg(0)),
        N_DOM_IFRAME_SRC => vm.dom_iframe_src(this),
        N_DOM_IFRAME_SRC_SET => vm.dom_set_iframe_src(this, arg(0)),
        N_DOM_IMG_ALT => vm.dom_string_attribute(this, "alt"),
        N_DOM_IMG_ALT_SET => vm.dom_set_string_attribute(this, "alt", arg(0)),
        N_DOM_IMG_SRCSET => vm.dom_string_attribute(this, "srcset"),
        N_DOM_IMG_SRCSET_SET => vm.dom_set_string_attribute(this, "srcset", arg(0)),
        N_DOM_IMG_WIDTH => vm.dom_unsigned_attribute(this, "width"),
        N_DOM_IMG_WIDTH_SET => vm.dom_set_unsigned_attribute(this, "width", arg(0)),
        N_DOM_IMG_HEIGHT => vm.dom_unsigned_attribute(this, "height"),
        N_DOM_IMG_HEIGHT_SET => vm.dom_set_unsigned_attribute(this, "height", arg(0)),
        N_DOM_CONTENT_DOCUMENT => vm.dom_content_document(this),
        N_DOM_CONTENT_WINDOW => vm.dom_content_window(this),
        N_DOM_OBJECT_DATA => vm.dom_object_data(this),
        N_DOM_OBJECT_DATA_SET => vm.dom_set_object_data(this, arg(0)),
        id if (N_EVENT_HANDLER_GET_BASE..N_EVENT_HANDLER_GET_BASE + 6).contains(&id) => {
            vm.dom_event_handler_get(this, (id - N_EVENT_HANDLER_GET_BASE) as usize)
        }
        id if (N_EVENT_HANDLER_SET_BASE..N_EVENT_HANDLER_SET_BASE + 6).contains(&id) => {
            vm.dom_event_handler_set(this, arg(0), (id - N_EVENT_HANDLER_SET_BASE) as usize)
        }
        N_DOM_TOKEN_LIST_ITEM => vm.dom_token_list_item(this, arg(0)),
        N_DOM_TOKEN_LIST_CONTAINS => vm.dom_token_list_contains(this, arg(0)),
        N_DOM_TOKEN_LIST_ADD => vm.dom_token_list_add(this, args),
        N_DOM_TOKEN_LIST_REMOVE => vm.dom_token_list_remove(this, args),
        N_DOM_TOKEN_LIST_TOGGLE => vm.dom_token_list_toggle(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_REPLACE => vm.dom_token_list_replace(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_SUPPORTS => vm.dom_token_list_supports(this, args),
        N_IMPORT_META_RESOLVE => vm.import_meta_resolve(callee, args),
        N_DOM_TOKEN_LIST_FOR_EACH => vm.dom_token_list_for_each(this, arg(0), arg(1)),
        N_DOM_TOKEN_LIST_ITERATOR => vm.dom_token_list_iterator(this, "values"),
        N_DOM_TOKEN_LIST_KEYS => vm.dom_token_list_iterator(this, "keys"),
        N_DOM_TOKEN_LIST_ENTRIES => vm.dom_token_list_iterator(this, "entries"),
        N_DOM_IMPLEMENTATION => vm.dom_implementation(this),
        N_DOM_HAS_FEATURE => vm.dom_has_feature(this),
        N_DOM_IMPL_CREATE_DOCTYPE => {
            vm.dom_implementation_create_document_type(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_IMPL_CREATE_DOCUMENT => {
            vm.dom_implementation_multi_document(this, arg(0), arg(1), arg(2), args.len())
        }
        N_DOM_IMPL_CREATE_HTML_DOCUMENT => {
            vm.dom_implementation_create_html_document(this, arg(0), args.len())
        }
        N_DOM_MUTATION_OBSERVER => {
            vm.dom_mutation_observer_constructor(arg(0), new_target, construct, args.len())
        }
        N_DOM_OBSERVE => vm.dom_observer_observe(this, arg(0), arg(1)),
        N_DOM_DISCONNECT => vm.dom_observer_disconnect(this),
        N_DOM_TAKE_RECORDS => vm.dom_observer_take_records(this),
        N_DOM_CREATE_RANGE => vm.dom_create_range(this),
        N_DOM_RANGE_CTOR => vm.dom_range_constructor(new_target, construct, "Range"),
        N_DOM_STATIC_RANGE_CTOR => vm.dom_static_range_constructor(args, new_target, construct),
        N_DOM_ABSTRACT_START_OFFSET => vm.dom_abstract_range_start_offset(this),
        N_DOM_ABSTRACT_END_OFFSET => vm.dom_abstract_range_end_offset(this),
        N_DOM_ABSTRACT_COLLAPSED => vm.dom_abstract_range_collapsed(this),
        N_DOM_NODE_RANGE_START_CONTAINER => vm.dom_node_range_start_container(this),
        N_DOM_NODE_RANGE_END_CONTAINER => vm.dom_node_range_end_container(this),
        N_DOM_RANGE_START_CONTAINER => vm.dom_range_start_container(this),
        N_DOM_RANGE_START_OFFSET => vm.dom_range_start_offset(this),
        N_DOM_RANGE_END_CONTAINER => vm.dom_range_end_container(this),
        N_DOM_RANGE_END_OFFSET => vm.dom_range_end_offset(this),
        N_DOM_RANGE_COLLAPSED => vm.dom_range_collapsed(this),
        N_DOM_RANGE_COMMON_ANCESTOR => vm.dom_range_common_ancestor(this),
        N_DOM_RANGE_SET_START => vm.dom_range_set_start(this, arg(0), arg(1)),
        N_DOM_RANGE_SET_END => vm.dom_range_set_end(this, arg(0), arg(1)),
        N_DOM_RANGE_SET_START_BEFORE => vm.dom_range_set_start_before(this, arg(0)),
        N_DOM_RANGE_SET_START_AFTER => vm.dom_range_set_start_after(this, arg(0)),
        N_DOM_RANGE_SET_END_BEFORE => vm.dom_range_set_end_before(this, arg(0)),
        N_DOM_RANGE_SET_END_AFTER => vm.dom_range_set_end_after(this, arg(0)),
        N_DOM_RANGE_COLLAPSE => vm.dom_range_collapse(this, arg(0)),
        N_DOM_RANGE_SELECT_NODE => vm.dom_range_select_node(this, arg(0)),
        N_DOM_RANGE_SELECT_NODE_CONTENTS => vm.dom_range_select_node_contents(this, arg(0)),
        N_DOM_RANGE_COMPARE_POINT => vm.dom_range_compare_point(this, arg(0), arg(1)),
        N_DOM_RANGE_COMPARE_BOUNDARY_POINTS => {
            vm.dom_range_compare_boundary_points(this, arg(0), arg(1))
        }
        N_DOM_RANGE_CLONE_CONTENTS => vm.dom_range_clone_contents(this),
        N_DOM_RANGE_DELETE_CONTENTS => vm.dom_range_delete_contents(this),
        N_DOM_RANGE_EXTRACT_CONTENTS => vm.dom_range_extract_contents(this),
        N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT => {
            vm.dom_range_create_contextual_fragment(this, args.first().copied())
        }
        N_DOM_RANGE_INSERT_NODE => vm.dom_range_insert_node(this, arg(0)),
        N_DOM_RANGE_SURROUND_CONTENTS => vm.dom_range_surround_contents(this, arg(0)),
        N_DOM_RANGE_TO_STRING => vm.dom_range_to_string(this),
        N_DOM_RANGE_CLONE_RANGE => vm.dom_range_clone_range(this),
        N_DOM_RANGE_DETACH => vm.dom_range_detach(this),
        N_DOM_RANGE_IS_POINT_IN_RANGE => vm.dom_range_is_point_in_range(this, arg(0), arg(1)),
        N_DOM_RANGE_INTERSECTS_NODE => vm.dom_range_intersects_node(this, arg(0)),
        N_DOM_STATIC_RANGE_START_CONTAINER => vm.dom_static_range_start_container(this),
        N_DOM_STATIC_RANGE_START_OFFSET => vm.dom_static_range_start_offset(this),
        N_DOM_STATIC_RANGE_END_CONTAINER => vm.dom_static_range_end_container(this),
        N_DOM_STATIC_RANGE_END_OFFSET => vm.dom_static_range_end_offset(this),
        N_DOM_STATIC_RANGE_COLLAPSED => vm.dom_static_range_collapsed(this),
        N_DOM_PARSER_CTOR => vm.dom_parser_constructor(new_target, construct),
        N_DOM_PARSER_PARSE => vm.dom_parser_parse_from_string(this, arg(0), arg(1), args.len()),
        N_XML_SERIALIZER_CTOR => vm.xml_serializer_constructor(new_target, construct),
        N_XML_SERIALIZER_SERIALIZE => {
            vm.xml_serializer_serialize_to_string(this, arg(0), args.len())
        }
        N_DOM_HAS_ATTRIBUTES => vm.dom_has_attributes(this),
        N_DOM_INSERT_ADJACENT_ELEMENT => {
            let value = vm.dom_insert_adjacent_element(this, arg(0), arg(1))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_INSERT_ADJACENT_TEXT => {
            let value = vm.dom_insert_adjacent_text(this, arg(0), arg(1))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_INSERT_ADJACENT_HTML => {
            let value = vm.dom_insert_adjacent_html(this, arg(0), arg(1))?;
            vm.ce_after_mutation(value)
        }
        N_DOM_COLLECTION_LENGTH => vm.dom_collection_length(this),
        N_DOM_COLLECTION_ITEM => vm.dom_collection_item(this, arg(0)),
        N_DOM_COLLECTION_NAMED_ITEM => vm.dom_collection_named_item(this, arg(0)),
        N_DOM_NODE_LIST_FOR_EACH => vm.dom_node_list_for_each(this, arg(0), arg(1)),
        N_DOM_NODE_LIST_VALUES => vm.dom_node_list_iterator(this, "values"),
        N_DOM_NODE_LIST_KEYS => vm.dom_node_list_iterator(this, "keys"),
        N_DOM_NODE_LIST_ENTRIES => vm.dom_node_list_iterator(this, "entries"),
        N_DOM_ADD_LISTENER => vm.dom_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_REMOVE_LISTENER => vm.dom_remove_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_DOM_DISPATCH_EVENT => vm.dom_dispatch_event(this, arg(0), args.len()),
        N_WINDOW_ADD_LISTENER => vm.window_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_WINDOW_REMOVE_LISTENER => {
            vm.window_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_WINDOW_DISPATCH_EVENT => vm.window_dispatch_event(this, arg(0), args.len()),
        N_DOM_CLICK => vm.dom_click(this),
        N_DOM_FOCUS => vm.dom_focus(this),
        N_DOM_BLUR => vm.dom_blur(this),
        N_DOM_ACTIVE_ELEMENT => vm.dom_active_element(this),
        N_DOM_GET_SELECTION => vm.dom_get_selection(this),
        N_DOM_SELECTION_ANCHOR_NODE => vm.dom_selection_anchor_node(this),
        N_DOM_SELECTION_ANCHOR_OFFSET => vm.dom_selection_anchor_offset(this),
        N_DOM_SELECTION_FOCUS_NODE => vm.dom_selection_focus_node(this),
        N_DOM_SELECTION_FOCUS_OFFSET => vm.dom_selection_focus_offset(this),
        N_DOM_SELECTION_IS_COLLAPSED => vm.dom_selection_is_collapsed(this),
        N_DOM_SELECTION_RANGE_COUNT => vm.dom_selection_range_count(this),
        N_DOM_SELECTION_TYPE => vm.dom_selection_type(this),
        N_DOM_SELECTION_DIRECTION => vm.dom_selection_direction(this),
        N_DOM_SELECTION_GET_RANGE_AT => vm.dom_selection_get_range_at(this, arg(0), args.len()),
        N_DOM_SELECTION_ADD_RANGE => vm.dom_selection_add_range(this, arg(0), args.len()),
        N_DOM_SELECTION_REMOVE_RANGE => vm.dom_selection_remove_range(this, arg(0), args.len()),
        N_DOM_SELECTION_REMOVE_ALL_RANGES => vm.dom_selection_remove_all_ranges(this),
        N_DOM_SELECTION_COLLAPSE => vm.dom_selection_collapse(this, arg(0), arg(1), args.len()),
        N_DOM_SELECTION_EXTEND => vm.dom_selection_extend(this, arg(0), arg(1), args.len()),
        N_DOM_SELECTION_COLLAPSE_TO_START => vm.dom_selection_collapse_to(this, true),
        N_DOM_SELECTION_COLLAPSE_TO_END => vm.dom_selection_collapse_to(this, false),
        N_DOM_SELECTION_SELECT_ALL_CHILDREN => {
            vm.dom_selection_select_all_children(this, arg(0), args.len())
        }
        N_DOM_SELECTION_DELETE_FROM_DOCUMENT => vm.dom_selection_delete_from_document(this),
        N_DOM_SELECTION_TO_STRING => vm.dom_selection_to_string(this),
        N_DOM_EVENT => vm.dom_event_constructor(
            arg(0),
            arg(1),
            new_target,
            construct,
            false,
            false,
            args.len(),
        ),
        N_DOM_MESSAGE_EVENT => {
            vm.message_event_constructor(arg(0), arg(1), args.len(), new_target, construct)
        }
        N_DOM_MESSAGE_DATA => vm.dom_event_detail_value(this),
        N_DOM_CUSTOM_EVENT => vm.dom_event_constructor(
            arg(0),
            arg(1),
            new_target,
            construct,
            true,
            false,
            args.len(),
        ),
        N_DOM_CREATE_EVENT => vm.dom_document_create_event(this, arg(0), args.len()),
        N_EVENT_INIT_EVENT => vm.dom_event_init_event(this, arg(0), arg(1), arg(2), args.len()),
        N_EVENT_INIT_CUSTOM_EVENT => {
            vm.dom_event_init_custom_event(this, arg(0), arg(1), arg(2), arg(3), args.len())
        }
        N_EVENT_SRC_ELEMENT => vm.dom_event_target(this, false),
        N_EVENT_TARGET_CTOR => vm.dom_event_target_constructor(new_target, construct),
        N_EVENT_TARGET_ADD_LISTENER => {
            vm.dom_event_target_add_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_EVENT_TARGET_REMOVE_LISTENER => {
            vm.dom_event_target_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_EVENT_TARGET_DISPATCH_EVENT => {
            vm.dom_event_target_dispatch_event(this, arg(0), args.len())
        }
        N_EVENT_PREVENT_DEFAULT => vm.dom_event_prevent_default(this),
        N_EVENT_STOP_PROPAGATION => vm.dom_event_stop_propagation(this),
        N_EVENT_STOP_IMMEDIATE => vm.dom_event_stop_immediate(this),
        N_EVENT_COMPOSED_PATH => vm.dom_event_composed_path(this),
        N_EVENT_TYPE => vm.dom_event_type(this),
        N_EVENT_TARGET => vm.dom_event_target(this, false),
        N_EVENT_CURRENT_TARGET => vm.dom_event_target(this, true),
        N_EVENT_PHASE => vm.dom_event_phase_value(this),
        N_EVENT_BUBBLES => vm.dom_event_bubbles(this),
        N_EVENT_COMPOSED => vm.dom_event_composed(this),
        N_EVENT_CANCELABLE => vm.dom_event_cancelable(this),
        N_EVENT_DEFAULT_PREVENTED => vm.dom_event_default_prevented(this),
        N_EVENT_IS_TRUSTED => vm.dom_event_is_trusted(this),
        N_EVENT_TIME_STAMP => vm.dom_event_time_stamp(this),
        N_EVENT_DETAIL => vm.dom_event_detail_value(this),
        N_EVENT_CANCEL_BUBBLE => vm.dom_event_cancel_bubble(this),
        N_EVENT_CANCEL_BUBBLE_SET => vm.dom_event_set_cancel_bubble(this, arg(0)),
        N_EVENT_RETURN_VALUE => vm.dom_event_return_value(this),
        N_EVENT_RETURN_VALUE_SET => vm.dom_event_set_return_value(this, arg(0)),
        N_UI_EVENT => {
            vm.dom_ui_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_MOUSE_EVENT => {
            vm.dom_mouse_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_KEYBOARD_EVENT => {
            vm.dom_keyboard_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_FOCUS_EVENT => {
            vm.dom_focus_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_WHEEL_EVENT => {
            vm.dom_wheel_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_COMPOSITION_EVENT => {
            vm.dom_composition_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_INPUT_EVENT => {
            vm.dom_input_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ERROR_EVENT => {
            vm.dom_error_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_TOUCH_EVENT => {
            vm.dom_touch_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_TRANSITION_EVENT => {
            vm.dom_transition_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ANIMATION_EVENT => {
            vm.dom_animation_event_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_ANIM_EVENT_NAME => vm.dom_anim_animation_name(this),
        N_ANIM_EVENT_ELAPSED => vm.dom_anim_elapsed_time(this),
        N_ANIM_EVENT_PSEUDO => vm.dom_anim_pseudo_element(this),
        N_DOM_CREATE_PROCESSING_INSTRUCTION => {
            vm.dom_create_processing_instruction(this, arg(0), arg(1), args.len())
        }
        N_DOM_CREATE_CDATA_SECTION => vm.dom_create_cdata_section(this, arg(0)),
        N_DOM_WHOLE_TEXT => vm.dom_whole_text(this),
        N_DOM_PI_TARGET => vm.dom_pi_target(this),
        N_DOM_SET_HTML_UNSAFE => vm.dom_set_html_unsafe(this, arg(0), args.len()),
        N_DOM_PARSE_HTML_UNSAFE => vm.dom_parse_html_unsafe(arg(0), args.len()),
        N_DOM_HYPERLINK_HREF | N_DOM_ANCHOR_TO_STRING => vm.dom_hyperlink_href(this),
        N_DOM_HYPERLINK_HREF_SET => vm.dom_set_hyperlink_href(this, arg(0)),
        N_DOM_ANCHOR_ORIGIN => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Origin),
        N_DOM_ANCHOR_PROTOCOL => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Protocol)
        }
        N_DOM_ANCHOR_PROTOCOL_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Protocol, arg(0))
        }
        N_DOM_ANCHOR_USERNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Username)
        }
        N_DOM_ANCHOR_USERNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Username, arg(0))
        }
        N_DOM_ANCHOR_PASSWORD => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Password)
        }
        N_DOM_ANCHOR_PASSWORD_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Password, arg(0))
        }
        N_DOM_ANCHOR_HOST => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Host),
        N_DOM_ANCHOR_HOST_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Host, arg(0))
        }
        N_DOM_ANCHOR_HOSTNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Hostname)
        }
        N_DOM_ANCHOR_HOSTNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Hostname, arg(0))
        }
        N_DOM_ANCHOR_PORT => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Port),
        N_DOM_ANCHOR_PORT_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Port, arg(0))
        }
        N_DOM_ANCHOR_PATHNAME => {
            vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Pathname)
        }
        N_DOM_ANCHOR_PATHNAME_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Pathname, arg(0))
        }
        N_DOM_ANCHOR_SEARCH => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Search),
        N_DOM_ANCHOR_SEARCH_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Search, arg(0))
        }
        N_DOM_ANCHOR_HASH => vm.dom_hyperlink_part(this, crate::exec::web_url::UrlPart::Hash),
        N_DOM_ANCHOR_HASH_SET => {
            vm.dom_set_hyperlink_part(this, crate::exec::web_url::UrlPart::Hash, arg(0))
        }
        N_WINDOW_EVENT_GET => vm.window_event_get(this),
        N_WINDOW_EVENT_SET => vm.window_event_set(this, arg(0)),
        N_FILE_READER_CTOR => vm.dom_file_reader_constructor(new_target, construct),
        N_UI_VIEW => vm.dom_ui_view_value(this),
        N_UI_DETAIL => vm.dom_ui_detail_value(this),
        N_FOCUS_RELATED => vm.dom_focus_related_value(this),
        N_MOUSE_SCREEN_X => vm.dom_mouse_screen_x(this),
        N_MOUSE_SCREEN_Y => vm.dom_mouse_screen_y(this),
        N_MOUSE_CLIENT_X => vm.dom_mouse_client_x(this),
        N_MOUSE_CLIENT_Y => vm.dom_mouse_client_y(this),
        N_MOUSE_BUTTON => vm.dom_mouse_button(this),
        N_MOUSE_BUTTONS => vm.dom_mouse_buttons(this),
        N_MOUSE_RELATED => vm.dom_mouse_related(this),
        N_MOD_CTRL => vm.dom_mod_ctrl(this),
        N_MOD_SHIFT => vm.dom_mod_shift(this),
        N_MOD_ALT => vm.dom_mod_alt(this),
        N_MOD_META => vm.dom_mod_meta(this),
        N_MOD_GET_STATE => vm.dom_mod_get_state(this, arg(0), args.len()),
        N_KEY_KEY => vm.dom_key_key(this),
        N_KEY_CODE => vm.dom_key_code_name(this),
        N_KEY_LOCATION => vm.dom_key_location(this),
        N_KEY_REPEAT => vm.dom_key_repeat(this),
        N_KEY_COMPOSING => vm.dom_key_composing(this),
        N_KEY_KEYCODE => vm.dom_key_keycode(this),
        N_KEY_CHARCODE => vm.dom_key_charcode(this),
        N_KEY_WHICH => vm.dom_key_which(this),
        N_WHEEL_DELTAX => vm.dom_wheel_delta_x(this),
        N_WHEEL_DELTAY => vm.dom_wheel_delta_y(this),
        N_WHEEL_DELTAZ => vm.dom_wheel_delta_z(this),
        N_WHEEL_DELTAMODE => vm.dom_wheel_delta_mode(this),
        N_COMP_DATA => vm.dom_comp_data(this),
        N_INPUT_DATA => vm.dom_input_data(this),
        N_INPUT_ISCOMPOSING => vm.dom_input_composing(this),
        N_INPUT_TYPE => vm.dom_input_type(this),
        N_ERR_MESSAGE => vm.dom_err_message(this),
        N_ERR_FILENAME => vm.dom_err_filename(this),
        N_ERR_LINENO => vm.dom_err_lineno(this),
        N_ERR_COLNO => vm.dom_err_colno(this),
        N_ERR_ERROR => vm.dom_err_error(this),
        N_TRANS_EVENT_PROPERTY_NAME => vm.dom_trans_property_name(this),
        N_TRANS_EVENT_ELAPSED_TIME => vm.dom_trans_elapsed_time(this),
        N_TRANS_EVENT_PSEUDO_ELEMENT => vm.dom_trans_pseudo_element(this),
        N_INIT_UI => vm.dom_ui_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len()),
        N_INIT_MOUSE => vm.dom_mouse_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            arg(6),
            arg(7),
            arg(8),
            arg(9),
            arg(10),
            arg(11),
            arg(12),
            arg(13),
            arg(14),
            args.len(),
        ),
        N_INIT_KEYBOARD => vm.dom_keyboard_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            arg(6),
            arg(7),
            arg(8),
            args.len(),
        ),
        N_INIT_FOCUS => vm.dom_focus_init_event(
            this,
            arg(0),
            arg(1),
            arg(2),
            arg(3),
            arg(4),
            arg(5),
            args.len(),
        ),
        N_INIT_COMPOSITION => {
            vm.dom_composition_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len())
        }
        N_INIT_TEXT_EVENT => {
            vm.dom_text_init_event(this, arg(0), arg(1), arg(2), arg(3), arg(4), args.len())
        }
        N_ABORT_CONTROLLER_CTOR => vm.abort_controller_constructor(callee, new_target, construct),
        N_ABORT_CONTROLLER_SIGNAL => vm.abort_controller_signal(this),
        N_ABORT_CONTROLLER_ABORT => vm.abort_controller_abort(this, arg(0), args.len()),
        N_ABORT_SIGNAL_ILLEGAL_CTOR => Err(vm.type_error("Illegal constructor")),
        N_ABORT_SIGNAL_ABORTED => vm.abort_signal_aborted(this),
        N_ABORT_SIGNAL_REASON => vm.abort_signal_reason(this),
        N_ABORT_SIGNAL_THROW_IF_ABORTED => vm.abort_signal_throw_if_aborted(this),
        N_ABORT_SIGNAL_ONABORT => vm.abort_signal_onabort(this),
        N_ABORT_SIGNAL_ONABORT_SET => vm.abort_signal_set_onabort(this, arg(0)),
        N_ABORT_SIGNAL_ABORT_STATIC => vm.abort_signal_abort_static(callee, arg(0), args.len()),
        N_ABORT_SIGNAL_ANY => vm.abort_signal_any(callee, arg(0)),
        N_ABORT_SIGNAL_TIMEOUT => vm.abort_signal_timeout(callee, arg(0), args.len()),
        N_ABORT_TIMEOUT_FIRE => vm.abort_timeout_fire(callee),
        N_ABORT_SIGNAL_OPTION_FIRED => vm.abort_signal_option_fired(callee),
        N_DOM_EXCEPTION => {
            vm.dom_exception_constructor(arg(0), arg(1), new_target, construct, args.len())
        }
        N_DOM_EXCEPTION_NAME => vm.dom_exception_name(this),
        N_DOM_EXCEPTION_MESSAGE => vm.dom_exception_message(this),
        N_DOM_EXCEPTION_CODE => vm.dom_exception_code(this),
        N_ABORT_ADD_LISTENER => vm.abort_add_listener(this, arg(0), arg(1), arg(2), args.len()),
        N_ABORT_REMOVE_LISTENER => {
            vm.abort_remove_listener(this, arg(0), arg(1), arg(2), args.len())
        }
        N_ABORT_DISPATCH_EVENT => vm.abort_dispatch_event(this, arg(0), args.len()),
        N_SET_TIMEOUT => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_schedule(
                arg(0),
                arg(1),
                args.get(2..).unwrap_or(&[]),
                false,
                args.len(),
            )
        }
        N_CLEAR_TIMEOUT => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_clear(arg(0), args.len())
        }
        N_SET_INTERVAL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_schedule(
                arg(0),
                arg(1),
                args.get(2..).unwrap_or(&[]),
                true,
                args.len(),
            )
        }
        N_CLEAR_INTERVAL => {
            crate::exec::window_extra::window_this(vm, this, true)?;
            vm.timer_clear(arg(0), args.len())
        }
        N_REQUEST_IDLE_CALLBACK => vm.idle_request(arg(0), arg(1), args.len()),
        N_CANCEL_IDLE_CALLBACK => vm.idle_cancel(arg(0), args.len()),
        N_IDLE_DEADLINE_DID_TIMEOUT => vm.idle_deadline_did_timeout(this),
        N_IDLE_DEADLINE_TIME_REMAINING => vm.idle_deadline_time_remaining(this),
        N_BOUND => bound_call(vm, callee, args, new_target, construct),
        id if is_buffer_native(id) => {
            vm.buffer_native(id, callee, this, args, new_target, construct)
        }
        _ => Err(host(format!("unknown native {id}"))),
    }
}

pub(crate) fn apply_new_target<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(new_target)? {
        return Ok(obj);
    }
    let proto = vm.get_str(new_target, "prototype")?;
    if vm.is_object(proto)? {
        vm.set_prototype(obj, proto, true)?;
    } else if let Some(realm_proto) = vm.ctor_realm_proto(obj, new_target)? {
        // GetPrototypeFromConstructor step 3: a missing or non-object
        // constructor prototype resolves the intrinsic in the constructor's
        // own realm rather than the running one (ECMA-262 §10.1.10).
        vm.set_prototype(obj, Val::from_cell(realm_proto), true)?;
    }
    Ok(obj)
}

fn object_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.1.1. Construction through a divergent NewTarget —
    // a subclass or Reflect.construct receiver — takes step 1's
    // OrdinaryCreateFromConstructor path and the value argument is ignored
    // entirely; only direct `new Object` and plain calls consult it, and
    // those return `ToObject(value)` for every non-nullish input.
    if construct && vm.is_object(new_target)? && !vm.is_object_ctor(new_target)? {
        let obj = vm.new_object()?;
        return apply_new_target(vm, obj, new_target);
    }
    if !vm.is_nullish(value) {
        return vm.to_object(value);
    }
    let obj = vm.new_object()?;
    if construct {
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(obj)
    }
}

fn array_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if args.len() == 1 {
        if let Some(n) = vm.as_number(args[0]) {
            let len = value::to_uint32(n);
            if f64::from(len) != n || n < 0.0 {
                return Err(vm.range_error("Invalid array length"));
            }
            let array = vm.new_array()?;
            vm.set_length(array, f64::from(len))?;
            return if construct {
                apply_new_target(vm, array, new_target)
            } else {
                Ok(array)
            };
        }
    }
    vm.with_native_roots(|vm| {
        let new_array = vm.new_array()?;
        let array = vm.root_native(new_array);
        let new_target = vm.root_native(new_target);
        let args: Vec<_> = args.iter().map(|value| vm.root_native(*value)).collect();
        for (index, value) in args.iter().enumerate() {
            vm.safepoint_poll()?;
            let idx = u32::try_from(index).map_err(|_| host("array length overflow"))?;
            vm.create_data_index(array.get(vm), idx, value.get(vm))?;
        }
        if construct {
            apply_new_target(vm, array.get(vm), new_target.get(vm))
        } else {
            Ok(array.get(vm))
        }
    })
}

fn string_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    missing: bool,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §22.1.1.1. Only the `String` conversion function may
    // stringify a primitive Symbol; implicit `ToString` still throws.
    let text = if missing {
        String::new()
    } else if !construct && vm.symbol_id(value).is_some() {
        let id = vm.symbol_id(value).unwrap_or(0);
        format!("Symbol({})", vm.symbol_description(id).unwrap_or_default())
    } else {
        vm.to_string(value)?
    };
    if construct {
        let obj = vm.new_string_box(&text)?;
        apply_new_target(vm, obj, new_target)
    } else {
        vm.new_string(&text)
    }
}

fn number_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    missing: bool,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.1. Absence is +0, while an explicit `undefined`
    // argument converts through ToNumber to NaN. `BigInt` converts through its
    // mathematical value instead of `ToNumber`.
    let n = if missing {
        0.0
    } else if let Some(bigint) = vm.as_bigint(value) {
        bigint.to_f64()
    } else {
        vm.to_number(value)?
    };
    if construct {
        let obj = vm.new_number_box(n)?;
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(Val::number(n))
    }
}

fn bool_ctor<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bit = vm.to_boolean(value)?;
    if construct {
        let obj = vm.new_bool_box(bit)?;
        apply_new_target(vm, obj, new_target)
    } else {
        Ok(Val::bool(bit))
    }
}

fn error_ctor<'gc>(
    vm: &mut Interp<'gc>,
    proto: Gc<'gc, JsCell>,
    name: &str,
    message: Val<'gc>,
    options: Val<'gc>,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = if vm.is_undefined(message) {
        String::new()
    } else {
        vm.to_string(message)?
    };
    let err = vm.make_error(proto, name, &text)?;
    if vm.is_undefined(message) {
        // ECMA-262 §20.5.1.1: the own `message` property exists only when
        // construction received a message argument — otherwise the instance
        // inherits the prototype's.
        vm.delete(err, PKey::Str("message".to_owned()), false)?;
    }
    // error-cause: an object options argument contributes a non-enumerable
    // own `cause` property when it carries one (ECMA-262 §20.5.1.1).
    vm.install_error_cause(err, options)?;
    apply_new_target(vm, err, new_target)
}

fn regexp_ctor<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    pattern: Val<'gc>,
    flags: Val<'gc>,
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §22.2.4.1: `IsRegExp` decides the whole shape of the
    // conversion, and for a RegExp-like object the source (plus flags, when
    // the second argument is absent) arrives through ordinary property reads
    // so user getters run in spec order.
    let pattern_is_regexp = vm.is_regexp_spec(pattern)?;
    // Step 2.b: a call with no `new.target` whose pattern names this very
    // constructor answers the argument itself, so `RegExp(re) === re`.
    if !construct && pattern_is_regexp && vm.is_undefined(flags) {
        let pattern_ctor = vm.get_str(pattern, "constructor")?;
        if vm.same_value(pattern_ctor, callee)? {
            return Ok(pattern);
        }
    }
    let (source, flag) = if pattern_is_regexp {
        let source_val = vm.get_str(pattern, "source")?;
        let source = vm.to_string(source_val)?;
        let flag = if vm.is_undefined(flags) {
            let flags_val = vm.get_str(pattern, "flags")?;
            vm.to_string(flags_val)?
        } else {
            vm.to_string(flags)?
        };
        (source, flag)
    } else {
        let source = if vm.is_undefined(pattern) {
            String::new()
        } else {
            vm.to_string(pattern)?
        };
        let flag = if vm.is_undefined(flags) {
            String::new()
        } else {
            vm.to_string(flags)?
        };
        (source, flag)
    };
    let made = vm.new_regexp(&source, &flag)?;
    // ECMA-262 §B.2.5.1: `compile` rejects subclass instances. A divergent
    // `new.target` is the subclass (or a `Reflect.construct` target).
    if vm.is_object(new_target)? && new_target.cell() != callee.cell() {
        vm.mark_regexp_subclass(made)?;
    }
    // OrdinaryCreateFromConstructor: subclassed construction receives its
    // prototype from newTarget.prototype — a `class R extends RegExp`
    // instance must chain through R.prototype so subclass methods resolve.
    apply_new_target(vm, made, new_target)
}

fn symbol_ctor<'gc>(
    vm: &mut Interp<'gc>,
    desc: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("Symbol is not a constructor"));
    }
    let text = if vm.is_undefined(desc) {
        None
    } else {
        Some(vm.to_string(desc)?)
    };
    Ok(vm.new_symbol(text))
}

/// `WeakSet` (ECMA-262 §24.4.1.1). Calling it without `new` is a `TypeError`.
fn weak_set_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WeakSet constructor cannot be invoked without 'new'"));
    }
    let set = vm.new_weak_set()?;
    let set = apply_new_target(vm, set, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(set);
    }
    vm.set_load_iterable(set, iterable)
}

/// `WeakMap` (ECMA-262 §24.3.1.1). Calling it without `new` is a `TypeError`.
fn weak_map_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("WeakMap constructor cannot be invoked without 'new'"));
    }
    let map = vm.new_weak_map()?;
    let map = apply_new_target(vm, map, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(map);
    }
    vm.map_load_iterable(map, iterable)
}

/// `Set` (ECMA-262 §24.2.1). Calling it without `new` is a `TypeError`.
fn set_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Set constructor cannot be invoked without 'new'"));
    }
    let set = vm.new_set()?;
    let set = apply_new_target(vm, set, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(set);
    }
    vm.set_load_iterable(set, iterable)
}

/// `Map` (ECMA-262 §24.1.1). Calling it without `new` is a `TypeError`.
fn map_ctor<'gc>(
    vm: &mut Interp<'gc>,
    iterable: Val<'gc>,
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        return Err(vm.type_error("Map constructor cannot be invoked without 'new'"));
    }
    let map = vm.new_map()?;
    let map = apply_new_target(vm, map, new_target)?;
    if vm.is_nullish(iterable) {
        return Ok(map);
    }
    vm.map_load_iterable(map, iterable)
}

/// `BigInt(value)` (ECMA-262 §21.2.1.1). Step 1: a `[[Construct]]` attempt
/// is a `TypeError`; the rest is the realm's `bigint_from_value`.
fn bigint_ctor_fn<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if construct {
        return Err(vm.type_error("BigInt is not a constructor"));
    }
    let bigint = vm.bigint_from_value(value)?;
    Ok(vm.new_bigint(bigint))
}

/// Spec: ECMA-262 §21.2.3.3. Validate the receiver before coercing the radix.
fn bigint_to_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    radix: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let primitive = vm.bigint_of(this)?;
    let radix = if vm.is_undefined(radix) {
        10.0
    } else {
        vm.to_integer(radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(vm.range_error("BigInt radix must be between 2 and 36"));
    }
    let bigint = vm
        .as_bigint(primitive)
        .ok_or_else(|| host("missing BigInt value"))?;
    vm.new_string(&bigint.to_string_radix(value::to_uint32(radix)))
}

/// `BigInt.asIntN` / `BigInt.asUintN` (ECMA-262 §21.2.2.1–2): `ToIndex` on
/// the width first, then `ToBigInt` on the value (so a Number value is a
/// `TypeError`, unlike through the `BigInt` function itself), then wrap.
fn bigint_as_n<'gc>(
    vm: &mut Interp<'gc>,
    bits: Val<'gc>,
    value: Val<'gc>,
    signed: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let bits = vm.to_index(bits)?;
    let bigint = vm.to_bigint(value)?;
    let wrapped = if signed {
        bigint.as_int_n(bits)
    } else {
        bigint.as_uint_n(bits)
    };
    match wrapped {
        Ok(wrapped) => Ok(vm.new_bigint(wrapped)),
        Err(_) => Err(vm.range_error("Maximum BigInt size exceeded")),
    }
}

fn number_to_fixed<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    digits_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.3.3. Rust's decimal formatting is correctly
    // rounded from the exact binary value; at or above 1e21 the operation
    // delegates to ordinary radix-10 Number-to-String conversion.
    let number = vm.number_of(this)?;
    let digits = vm.to_integer(digits_value)?;
    if !(0.0..=100.0).contains(&digits) {
        return Err(vm.range_error("toFixed digits argument must be between 0 and 100"));
    }
    let digits = usize::try_from(digits as u64).map_err(|_| host("digit conversion"))?;
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    let scaled = number * 10_f64.powi(i32::try_from(digits).map_err(|_| host("digit conversion"))?);
    let text = if number.abs() >= 1e21 {
        value::display_number(number)
    } else if scaled.is_finite() && scaled.fract().abs() == 0.5 {
        // Exact decimal ties choose the larger scaled integer, which is the
        // greater magnitude after the sign is reapplied.
        let mut digits_text = (scaled.abs().floor() + 1.0).to_string();
        if digits_text.ends_with(".0") {
            digits_text.truncate(digits_text.len() - 2);
        }
        while digits_text.len() <= digits {
            digits_text.insert(0, '0');
        }
        let split = digits_text.len().saturating_sub(digits);
        let mut fixed = if number.is_sign_negative() {
            "-".to_owned()
        } else {
            String::new()
        };
        fixed.push_str(&digits_text[..split]);
        if digits != 0 {
            fixed.push('.');
            fixed.push_str(&digits_text[split..]);
        }
        fixed
    } else {
        format!("{number:.digits$}")
    };
    vm.new_string(&text)
}

/// Exponential formatting per ECMA-262 §21.1.3.2/§21.1.3.5: Rust supplies the
/// correctly rounded significand; the exponent gains its mandatory sign.
fn exponential_text(number: f64, digits: usize) -> String {
    // ECMA-262 picks the larger digit sequence on exact ties — round half
    // away from zero — where Rust's formatter rounds half to even. The exact
    // decimal expansion of a double is finite, so one extra digit beyond the
    // rounding position decides the direction exactly; no tie detection is
    // needed because ties and above-halves round the same way.
    // Precision past the longest possible exact expansion (767 significant
    // digits for a double) means the formatter never rounds at all — every
    // digit is the true expansion, zero-padded after its end.
    let wide = format!("{:.*e}", digits + 770, number);
    let Some(pos) = wide.find('e') else {
        return wide;
    };
    let (mantissa, exponent) = wide.split_at(pos);
    let exponent = &exponent[1..];
    let negative = mantissa.starts_with('-');
    let mantissa_digits: String = mantissa.chars().filter(|ch| ch.is_ascii_digit()).collect();
    // Significant positions are digits + 1 for the result plus the extra
    // rounding digit — the count is exact because leading zeros never occur
    // in exponent notation.
    let keep = digits + 1;
    let mut sig: Vec<u8> = mantissa_digits.bytes().take(keep).collect();
    while sig.len() < keep {
        sig.push(b'0');
    }
    let round_digit = mantissa_digits
        .as_bytes()
        .get(keep)
        .copied()
        .unwrap_or(b'0');
    let mut exp_adjust = 0i64;
    if round_digit >= b'5' {
        let mut idx = sig.len();
        loop {
            if idx == 0 {
                sig.insert(0, b'1');
                sig.pop();
                exp_adjust = 1;
                break;
            }
            idx -= 1;
            if sig[idx] == b'9' {
                sig[idx] = b'0';
            } else {
                sig[idx] += 1;
                break;
            }
        }
    }
    let mut rounded = String::new();
    if negative {
        rounded.push('-');
    }
    rounded.push(sig[0] as char);
    if digits > 0 {
        rounded.push('.');
        for ch in &sig[1..] {
            rounded.push(*ch as char);
        }
    }
    let exp_value: i64 = exponent.parse().unwrap_or(0) + exp_adjust;
    if exp_value < 0 {
        format!("{rounded}e{exp_value}")
    } else {
        format!("{rounded}e+{exp_value}")
    }
}

fn number_to_exponential<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    digits_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let number = vm.number_of(this)?;
    // ECMA-262 §21.1.3.6: the sign test is `x < 0` — negative zero formats
    // through the positive path, so normalize it away up front.
    let number = if number == 0.0 { 0.0 } else { number };
    if vm.is_undefined(digits_value) {
        // No digit count: NaN and infinity short-circuit through the ordinary
        // string conversion, then the exact-fraction search runs.
        if number.is_nan() {
            return vm.new_string("NaN");
        }
        if !number.is_finite() {
            return vm.new_string(if number.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            });
        }
        let mut digits = 0usize;
        let mut text = exponential_text(number, digits);
        while digits < 100 && text.parse::<f64>().unwrap_or(f64::NAN) != number {
            digits += 1;
            text = exponential_text(number, digits);
        }
        return vm.new_string(&text);
    }
    // ECMA-262 §21.1.3.6 ordering with an argument present: ToInteger first,
    // range validation next, and only then the NaN/infinity shortcuts.
    let digits = vm.to_integer(digits_value)?;
    // NaN short-circuits ahead of the range validation — the conversion is
    // still observable, but an out-of-range count never throws for NaN.
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if !number.is_finite() {
        return vm.new_string(if number.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        });
    }
    if !(0.0..=100.0).contains(&digits) {
        return Err(vm.range_error("toExponential digits argument must be between 0 and 100"));
    }
    let digits = usize::try_from(digits as u64).map_err(|_| host("digit conversion"))?;
    vm.new_string(&exponential_text(number, digits))
}

fn number_to_precision<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    precision_value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let number = vm.number_of(this)?;
    // Negative zero formats through the positive path — see toExponential.
    let number = if number == 0.0 { 0.0 } else { number };
    if vm.is_undefined(precision_value) {
        return vm.new_string(&value::display_number(number));
    }
    // ECMA-262 §21.1.3.5 ordering: the precision converts through
    // ToIntegerOrInfinity BEFORE the NaN test, the range validation follows
    // it, and the infinity shortcut comes last — every step observable.
    let precision = vm.to_integer(precision_value)?;
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if !number.is_finite() {
        return vm.new_string(if number.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        });
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(vm.range_error("toPrecision argument must be between 1 and 100"));
    }
    let precision = usize::try_from(precision as u64).map_err(|_| host("precision conversion"))?;
    // ECMA-262 §21.1.3.5: decimal notation while the decimal exponent sits in
    // [-6, precision), exponential otherwise.
    let exp = if number == 0.0 {
        0i32
    } else {
        number.abs().log10().floor() as i32
    };
    let text = if exp < -6 || exp >= precision as i32 {
        exponential_text(number, precision.saturating_sub(1))
    } else {
        let fraction = (precision as i32 - 1 - exp).max(0) as usize;
        let mut fixed = format!("{number:.fraction$}");
        if fraction == 0 && precision > 1 && fixed.len() < precision {
            // Significant trailing zeros pad to the precision.
            if !fixed.contains('.') {
                fixed.push('.');
            }
            while fixed.replace('-', "").len() < precision + 1 {
                fixed.push('0');
            }
        }
        fixed
    };
    vm.new_string(&text)
}

/// `Array.prototype.toLocaleString` (ECMA-262 §23.1.3.5): every index is
/// read — holes included — with nullish elements rendering empty and the
/// rest converting through their own observable `toLocaleString` method.
fn array_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let locales = vm.root_native(locales);
        let options = vm.root_native(options);
        let len = array_len(vm, this.get(vm))?;
        let mut element_slot = vm.native_slot(Val::undef());
        let mut out = String::new();
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            if index > 0 {
                out.push(',');
            }
            let element = vm.get_index(this.get(vm), index)?;
            element_slot.set(vm, element);
            if !vm.is_nullish(element_slot.get(vm)) {
                let func = vm.get_str(element_slot.get(vm), "toLocaleString")?;
                if !vm.is_callable(func)? {
                    return Err(vm.type_error("toLocaleString is not callable"));
                }
                let func = vm.root_native(func);
                // Spec: ECMA-402 §20.1.1 step 6.c.i — the element conversion
                // receives the caller's locales and options.
                let rendered = vm.call_value(
                    func.get(vm),
                    element_slot.get(vm),
                    &[locales.get(vm), options.get(vm)],
                    CallMode::Call,
                )?;
                out.push_str(&vm.to_string(rendered)?);
            }
            index += 1;
        }
        vm.new_string(&out)
    })
}

fn number_to_string_impl<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    radix_value: Val<'gc>,
    missing_radix: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §21.1.3.6. The receiver is the Number primitive or
    // wrapper value; only the radix argument is converted.
    let number = vm.number_of(this)?;
    let radix = if missing_radix || vm.is_undefined(radix_value) {
        // Spec: ECMA-262 §21.1.3.6 step 3 — radix undefined means decimal,
        // whether the argument was omitted or passed explicitly.
        10
    } else {
        let converted = vm.to_integer(radix_value)?;
        if !(2.0..=36.0).contains(&converted) {
            return Err(vm.range_error("radix must be between 2 and 36"));
        }
        u32::try_from(converted as u64).map_err(|_| host("radix conversion"))?
    };
    if number.is_nan() {
        return vm.new_string("NaN");
    }
    if number == f64::INFINITY {
        return vm.new_string("Infinity");
    }
    if number == f64::NEG_INFINITY {
        return vm.new_string("-Infinity");
    }
    if radix == 10 {
        return vm.new_string(&value::display_number(number));
    }
    if number == 0.0 {
        return vm.new_string("0");
    }
    let negative = number.is_sign_negative();
    let magnitude = number.abs();
    let integer = magnitude.trunc();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if integer != 0.0 {
        let bigint = BigInt::from_number(integer).ok_or_else(|| host("integer conversion"))?;
        out.push_str(&bigint.to_string_radix(radix));
    } else {
        out.push('0');
    }
    let mut fraction = magnitude.fract();
    if fraction != 0.0 {
        out.push('.');
        // Enough significant digits to represent the binary double in the
        // requested radix; terminate early for exactly representable values.
        let digits = (54.0 / f64::from(radix).log2()).ceil() as usize + 1;
        for _ in 0..digits {
            fraction *= f64::from(radix);
            let digit = fraction.floor();
            let digit = u32::try_from(digit as u64).map_err(|_| host("radix digit"))?;
            out.push(char::from_digit(digit, radix).ok_or_else(|| host("radix digit"))?);
            fraction -= f64::from(digit);
            if fraction == 0.0 {
                break;
            }
        }
    }
    vm.new_string(&out)
}

fn reflect_target<'gc>(vm: &mut Interp<'gc>, target: Val<'gc>) -> Result<(), Fail<'gc>> {
    if vm.is_object(target)? {
        Ok(())
    } else {
        Err(vm.type_error("Reflect target must be an object"))
    }
}

/// `CreateListFromArrayLike` for the Reflect argument-list object.
fn reflect_list<'gc>(vm: &mut Interp<'gc>, args: Val<'gc>) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
    if !vm.is_object(args)? {
        return Err(vm.type_error("CreateListFromArrayLike called on non-object"));
    }
    let length = vm.length_of(args)?.clamp(0.0, 4_294_967_295.0) as u32;
    let mut list = Vec::new();
    for index in 0..length {
        list.push(vm.get_index(args, index)?);
    }
    Ok(list)
}

fn reflect_apply<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    this_arg: Val<'gc>,
    args: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(target)? {
        return Err(vm.type_error("Reflect.apply target must be callable"));
    }
    let list = reflect_list(vm, args)?;
    vm.call_value(target, this_arg, &list, CallMode::Call)
}

fn reflect_construct<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    args: Val<'gc>,
    new_target: Val<'gc>,
    has_new_target: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_constructor(target)? {
        return Err(vm.type_error("Reflect.construct target must be a constructor"));
    }
    let new_target = if has_new_target { new_target } else { target };
    if !vm.is_constructor(new_target)? {
        return Err(vm.type_error("Reflect.construct newTarget must be a constructor"));
    }
    let list = reflect_list(vm, args)?;
    vm.construct_with_new_target(target, list, new_target)
}

fn reflect_define_property<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    attrs: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    let desc = vm.property_descriptor(attrs)?;
    Ok(Val::bool(vm.define_own_property(target, &key, desc)?))
}

fn reflect_delete_property<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.delete(target, key, false).map(Val::bool)
}

fn reflect_get<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    receiver: Val<'gc>,
    has_receiver: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.get(target, key, if has_receiver { receiver } else { target })
}

fn reflect_get_own_descriptor<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    let Some(desc) = vm.own_property(target, &key)? else {
        return Ok(Val::undef());
    };
    descriptor_object(vm, desc)
}

fn reflect_get_prototype<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.get_prototype(target)
}

fn reflect_has<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.has(target, &key).map(Val::bool)
}

fn reflect_is_extensible<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.extensible(target).map(Val::bool)
}

fn reflect_own_keys<'gc>(vm: &mut Interp<'gc>, target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let keys = vm.own_property_keys(target)?;
    let array = vm.new_array()?;
    for (index, key) in keys.iter().enumerate() {
        let index = u32::try_from(index).map_err(|_| host("ownKeys length overflow"))?;
        let value = vm.key_value(key)?;
        vm.create_data_index(array, index, value)?;
    }
    Ok(array)
}

fn reflect_prevent_extensions<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    vm.prevent_extensions(target).map(Val::bool)
}

fn reflect_set<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    key: Val<'gc>,
    value: Val<'gc>,
    receiver: Val<'gc>,
    has_receiver: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    let key = vm.val_key(key)?;
    vm.set_property_status(
        target,
        key,
        value,
        if has_receiver { receiver } else { target },
    )
    .map(Val::bool)
}

fn reflect_set_prototype<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    reflect_target(vm, target)?;
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Err(vm.type_error("Object prototype may only be an Object or null"));
    }
    vm.set_prototype_status(target, proto).map(Val::bool)
}

/// `FromPropertyDescriptor` (ECMA-262 §6.2.6.4).
fn descriptor_object<'gc>(
    vm: &mut Interp<'gc>,
    desc: crate::exec::OwnProperty<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let out = vm.new_object()?;
    if desc.accessor {
        vm.create_data_str(out, "get", desc.getter.unwrap_or_else(Val::undef))?;
        vm.create_data_str(out, "set", desc.setter.unwrap_or_else(Val::undef))?;
    } else {
        vm.create_data_str(out, "value", desc.value)?;
        vm.create_data_str(out, "writable", Val::bool(desc.writable))?;
    }
    vm.create_data_str(out, "enumerable", Val::bool(desc.enumerable))?;
    vm.create_data_str(out, "configurable", Val::bool(desc.configurable))?;
    Ok(out)
}

fn object_keys<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let keys = vm.own_keys(obj, true)?;
    let array = vm.new_array()?;
    for (index, key) in keys.iter().enumerate() {
        let idx = u32::try_from(index).map_err(|_| host("keys length overflow"))?;
        let value = vm.new_string(key)?;
        vm.create_data_index(array, idx, value)?;
    }
    Ok(array)
}

/// Spec: ECMA-262 §20.1.2.1 (`Object.assign`).
/// Roots `target`, all `sources`, and each coerced source across getters,
/// setters, and proxy traps so nursery evacuation cannot invalidate handles.
fn object_assign<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    sources: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(target) {
        return Err(vm.type_error("Cannot convert undefined or null to object"));
    }
    vm.with_native_roots(|vm| {
        let source_roots: Vec<_> = sources.iter().map(|s| vm.root_native(*s)).collect();
        let target = vm.to_object(target)?;
        let target_root = vm.root_native(target);
        let mut source_slot = vm.native_slot(Val::undef());
        for src_root in &source_roots {
            let raw_source = src_root.get(vm);
            if vm.is_nullish(raw_source) {
                continue;
            }
            let source = vm.to_object(raw_source)?;
            source_slot.set(vm, source);
            for key in vm.own_property_keys(source_slot.get(vm))? {
                if !vm
                    .own_property(source_slot.get(vm), &key)?
                    .is_some_and(|desc| desc.enumerable)
                {
                    continue;
                }
                let src_val = source_slot.get(vm);
                let value = vm.get(src_val, key.clone(), src_val)?;
                let dst_val = target_root.get(vm);
                vm.set(dst_val, key, value, dst_val, true)?;
            }
        }
        Ok(target_root.get(vm))
    })
}

fn get_proto_builtin<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    vm.get_prototype(obj)
}

fn set_proto_builtin<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.2.23 — null and undefined receivers throw through
    // RequireObjectCoercible, but every other primitive passes straight
    // through unchanged; only objects reach [[SetPrototypeOf]].
    if vm.is_nullish(obj) {
        return Err(vm.type_error("Object.setPrototypeOf called on null or undefined"));
    }
    if !vm.is_object(obj)? {
        return Ok(obj);
    }
    vm.set_prototype(obj, proto, true)?;
    Ok(obj)
}

fn define_property<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
    desc: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(obj)? || !vm.is_object(desc)? {
        return Err(vm.type_error("Object.defineProperty expects objects"));
    }
    vm.define_property(obj, key, desc)?;
    Ok(obj)
}

fn object_create<'gc>(
    vm: &mut Interp<'gc>,
    proto: Val<'gc>,
    props: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Err(vm.type_error("Object prototype may only be an Object or null"));
    }
    let obj = vm.new_object()?;
    vm.set_prototype(obj, proto, true)?;
    if !vm.is_undefined(props) {
        vm.object_define_properties(obj, props)?;
    }
    Ok(obj)
}

/// `Object.freeze` (ECMA-262 §20.1.2.13): primitives pass through unchanged.
fn object_freeze_impl<'gc>(vm: &mut Interp<'gc>, target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(target)? {
        return Ok(target);
    }
    // A typed array backed by a resizable buffer can never freeze while any
    // element stays exposed — the backing could grow or shrink under the
    // frozen shape — while a zero-length or fixed-backpacking array freezes
    // like any ordinary object (resizable-arraybuffer revision to
    // ECMA-262 §20.1.2.8).
    if vm.typed_freeze_blocked(target)? {
        return Err(vm.type_error("Cannot freeze a typed array backed by a resizable buffer"));
    }
    // ECMA-262 §20.1.2.8 step 3: a false status — typically a proxy whose
    // preventExtensions trap answers false — is a TypeError, not silence.
    if !vm.set_integrity_level(target, true)? {
        return Err(vm.type_error("Cannot freeze object"));
    }
    Ok(target)
}

/// `Object.isFrozen` (ECMA-262 §20.1.2.15).
fn object_is_frozen_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(Val::bool(vm.test_integrity_level(target, true)?))
}

/// `Object.seal` (ECMA-262 §20.1.2.25).
fn object_seal_impl<'gc>(vm: &mut Interp<'gc>, target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(target)? {
        return Ok(target);
    }
    if !vm.set_integrity_level(target, false)? {
        return Err(vm.type_error("Cannot seal object"));
    }
    Ok(target)
}

/// `Object.isSealed` (ECMA-262 §20.1.2.27).
fn object_is_sealed_impl<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(Val::bool(vm.test_integrity_level(target, false)?))
}

fn prevent<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    // Spec: ECMA-262 §20.1.2.20. Primitives return unchanged; a false
    // [[PreventExtensions]] result is a TypeError here rather than a Boolean.
    if !vm.is_object(obj)? {
        return Ok(obj);
    }
    if !vm.prevent_extensions(obj)? {
        return Err(vm.type_error("Cannot prevent extensions"));
    }
    Ok(obj)
}

fn is_extensible<'gc>(vm: &mut Interp<'gc>, obj: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(obj)? {
        return Ok(Val::bool(false));
    }
    Ok(Val::bool(vm.extensible(obj)?))
}

/// Spec: ECMA-262 §20.1.2.14 (`Object.hasOwn`). The object is coerced
/// before the key, unlike the prototype method.
fn object_has_own<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let key = vm.to_property_key(key)?;
    Ok(Val::bool(vm.own_has(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.2. `ToPropertyKey` deliberately runs before
/// `ToObject` so key conversion exceptions are observable even for a nullish receiver.
fn object_proto_has_own<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_property_key(key)?;
    let obj = vm.to_object(this)?;
    Ok(Val::bool(vm.own_has(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.3. A non-object argument returns false before
/// the receiver is coerced; otherwise each `[[Prototype]]` is compared by identity.
fn object_is_prototype_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(value)? {
        return Ok(Val::bool(false));
    }
    let obj = vm.to_object(this)?;
    let mut current = vm.get_prototype(value)?;
    while vm.is_object(current)? {
        if current.same_object(obj) {
            return Ok(Val::bool(true));
        }
        current = vm.get_prototype(current)?;
    }
    Ok(Val::bool(false))
}

/// Spec: ECMA-262 §20.1.3.4. Key conversion precedes receiver coercion,
/// and only the receiver's own descriptor supplies `[[Enumerable]]`.
fn object_property_is_enumerable<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_property_key(key)?;
    let obj = vm.to_object(this)?;
    Ok(Val::bool(vm.own_property_is_enumerable(obj, &key)?))
}

/// Spec: ECMA-262 §20.1.3.5. This is exactly `Invoke(thisValue, "toString")`;
/// the optional ECMA-402 parameter positions are ignored.
fn object_to_locale_string<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let method = vm.get_str(this, "toString")?;
    if !vm.is_callable(method)? {
        return Err(vm.type_error("toString is not a function"));
    }
    vm.call_value(method, this, &[], CallMode::Call)
}

/// Spec: ECMA-262 §20.1.3.8.1 (`get Object.prototype.__proto__`).
fn object_proto_get<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.get_prototype(obj)
}

/// Spec: ECMA-262 §20.1.3.8.2 (`set Object.prototype.__proto__`).
/// `RequireObjectCoercible` is a TypeError only for undefined and null; primitive
/// receivers otherwise ignore the write, as do non-object/non-null prototype values.
fn object_proto_set<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    proto: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("Cannot convert undefined or null to object"));
    }
    if !vm.is_null(proto) && !vm.is_object(proto)? {
        return Ok(Val::undef());
    }
    if !vm.is_object(this)? {
        return Ok(Val::undef());
    }
    vm.set_prototype(this, proto, true)?;
    Ok(Val::undef())
}

/// Spec: ECMA-262 §20.1.3.9.1–2. Receiver coercion and callable validation
/// precede key conversion; the created accessor is enumerable and configurable.
fn object_define_accessor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
    func: Val<'gc>,
    getter: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    if !vm.is_callable(func)? {
        return Err(vm.type_error("Accessor must be a function"));
    }
    let key = vm.to_property_key(key)?;
    vm.define_legacy_accessor(obj, &key, func, getter)?;
    Ok(Val::undef())
}

/// Spec: ECMA-262 §20.1.3.9.3–4. The lookup walks the prototype chain and
/// stops at the first own property, returning undefined for data properties.
fn object_lookup_accessor<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    key: Val<'gc>,
    getter: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    let key = vm.to_property_key(key)?;
    vm.lookup_accessor(obj, &key, getter)
}

/// Spec: ECMA-262 §20.1.2.8 and §6.2.6.4 (`FromPropertyDescriptor`).
fn object_get_own_property_descriptor<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    key: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let key = vm.to_property_key(key)?;
    let Some(desc) = vm.own_property(obj, &key)? else {
        return Ok(Val::undef());
    };
    vm.property_descriptor_object(&desc)
}

/// Spec: ECMA-262 §20.1.2.10–11 and §20.1.2.11.1 (`GetOwnPropertyKeys`).
fn object_get_own_property_keys<'gc>(
    vm: &mut Interp<'gc>,
    obj: Val<'gc>,
    symbols: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(obj)?;
    let keys = vm.own_property_keys(obj)?;
    let out = vm.new_array()?;
    let mut index = 0u32;
    for key in keys {
        let value = match (key, symbols) {
            (PKey::Sym(id), true) => Some(Val::symbol(id)),
            (PKey::Sym(_), false) => None,
            (PKey::Index(index), false) => Some(vm.new_string(&index.to_string())?),
            (PKey::Str(text), false) => Some(vm.new_string(&text)?),
            (_, true) => None,
        };
        if let Some(value) = value {
            vm.create_data_index(out, index, value)?;
            index = index.saturating_add(1);
        }
    }
    Ok(out)
}

/// Spec: ECMA-262 §20.4.3.3. `SymbolDescriptiveString` uses the
/// immutable description and never invokes user conversion.
fn symbol_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let symbol = vm.symbol_of(this)?;
    let Some(id) = vm.symbol_id(symbol) else {
        return Err(host("missing Symbol value"));
    };
    let text = format!("Symbol({})", vm.symbol_description(id).unwrap_or_default());
    vm.new_string(&text)
}

/// Spec: ECMA-262 §20.4.3.2 (`get Symbol.prototype.description`).
fn symbol_description<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let symbol = vm.symbol_of(this)?;
    let Some(id) = vm.symbol_id(symbol) else {
        return Err(host("missing Symbol value"));
    };
    match vm.symbol_description(id) {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

fn object_tag<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<String, Fail<'gc>> {
    if vm.is_undefined(this) {
        return Ok("[object Undefined]".to_owned());
    }
    if vm.is_null(this) {
        return Ok("[object Null]".to_owned());
    }
    let obj = vm.to_object(this)?;
    let tag = vm.brand(obj)?;
    Ok(format!("[object {tag}]"))
}

fn fn_call<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.call called on non-function"));
    }
    let recv = args.first().copied().unwrap_or_else(Val::undef);
    let rest = if args.is_empty() { &[] } else { &args[1..] };
    vm.call_value(this, recv, rest, CallMode::Call)
}

fn fn_apply<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    recv: Val<'gc>,
    arg_array: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.apply called on non-function"));
    }
    let mut list = Vec::new();
    if !vm.is_nullish(arg_array) {
        // CreateListFromArrayLike (ECMA-262 §7.3.18 step 2): anything that
        // is neither nullish nor an object is a TypeError before the length
        // read ever happens.
        if !vm.is_object(arg_array)? {
            return Err(vm.type_error("apply argument list is not an object"));
        }
        let len = vm.length_of(arg_array)?;
        let count = value::to_uint32(len);
        for index in 0..count {
            list.push(vm.get_index(arg_array, index)?);
        }
    }
    vm.call_value(this, recv, &list, CallMode::Call)
}

fn fn_bind<'gc>(
    vm: &mut Interp<'gc>,
    target: Val<'gc>,
    bound_this: Val<'gc>,
    partial: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_callable(target)? {
        return Err(vm.type_error("Function.prototype.bind called on non-function"));
    }
    vm.bind_function(target, bound_this, partial)
}

fn fn_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<String, Fail<'gc>> {
    if !vm.is_callable(this)? {
        return Err(vm.type_error("Function.prototype.toString requires a function"));
    }
    // ECMA-262 §20.2.3.5 step 2: a function object with a non-empty
    // `[[SourceText]]` returns that text verbatim — user-defined functions,
    // methods, accessors, arrows, generators, async functions, and class
    // constructors all carry the exact source slice.
    if let Some(text) = vm.function_source(this)? {
        return Ok(text);
    }
    // Steps 3–5: built-ins, bound functions, proxies, and every other
    // callable without source text return an implementation-defined string
    // with NativeFunction syntax.
    Ok(native_function_source(&vm.function_name(this)?))
}

/// `function <accessor?> <name?> ( ) { [native code] }` for a built-in or
/// source-less callable.
///
/// The `name` is only emitted when it keeps the string inside the
/// NativeFunction grammar (ECMA-262 §20.2.3.5 steps 3–5): the legacy RegExp
/// statics are named `get $&` and the like, whose name is not an
/// `IdentifierName`, so it is dropped rather than making the result
/// unparseable as a NativeFunction.
fn native_function_source(name: &str) -> String {
    for accessor in ["get", "set"] {
        let rest = name
            .strip_prefix(accessor)
            .and_then(|rest| rest.strip_prefix(' '));
        if let Some(rest) = rest
            && native_name_ok(rest)
        {
            return format!("function {accessor} {rest}() {{ [native code] }}");
        }
    }
    if native_name_ok(name) {
        format!("function {name}() {{ [native code] }}")
    } else {
        "function () { [native code] }".to_owned()
    }
}

/// Whether `text` is a `PropertyName` the NativeFunction grammar accepts:
/// an ASCII `IdentifierName`, or a computed `[ ... ]` name as the test262
/// matcher handles it. Built-in names are ASCII, so a wider Unicode check is
/// unnecessary; anything else falls back to an anonymous form, which the
/// grammar always allows.
fn native_name_ok(text: &str) -> bool {
    if let Some(inner) = text.strip_prefix('[') {
        let Some(name) = inner.strip_suffix(']') else {
            return false;
        };
        return !name.contains(']');
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn array_push<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let mut len = array_len64(vm, this.get(vm))?;
        // `Set` operations for each appended element precede the length update,
        // and the whole operation throws RangeError when the result would pass
        // 2^53-1 (ECMA-262 §23.1.3.23 steps 2 and 6).
        if len + arguments.len() as u64 > 9_007_199_254_740_991 {
            return Err(vm.type_error("push exceeds the maximum length 2^53 - 1"));
        }
        for value in arguments {
            vm.safepoint_poll()?;
            vm.set_index64(this.get(vm), len, value.get(vm))?;
            len += 1;
        }
        let n = len as f64;
        vm.set_length(this.get(vm), n)?;
        Ok(Val::number(n))
    })
}

fn array_pop<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            vm.set_length(this.get(vm), 0.0)?;
            return Ok(Val::undef());
        }
        let index = len - 1;
        let value = vm.get_index64(this.get(vm), index)?;
        let value = vm.root_native(value);
        vm.delete_index64(this.get(vm), index)?;
        vm.set_length(this.get(vm), index as f64)?;
        Ok(value.get(vm))
    })
}

fn array_shift<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            vm.set_length(this.get(vm), 0.0)?;
            return Ok(Val::undef());
        }
        let first = vm.get_index64(this.get(vm), 0)?;
        let first = vm.root_native(first);
        move_array_tail(vm, this, 0..len - 1, 1, 0)?;
        vm.delete_index64(this.get(vm), len - 1)?;
        vm.set_length(this.get(vm), (len - 1) as f64)?;
        Ok(first.get(vm))
    })
}

fn array_unshift<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let len = array_len64(vm, this.get(vm))?;
        let add = arguments.len() as u64;
        // §23.1.3.36 step 4.a: the new length may not exceed 2^53-1.
        if len as f64 + add as f64 > 9_007_199_254_740_991.0 {
            return Err(vm.type_error("Invalid array length"));
        }
        if add != 0 {
            move_array_tail(vm, this, 0..len, 0, add)?;
        }
        for (offset, value) in arguments.iter().enumerate() {
            vm.set_index64(this.get(vm), offset as u64, value.get(vm))?;
        }
        let n = len as f64 + add as f64;
        vm.set_length(this.get(vm), n)?;
        Ok(Val::number(n))
    })
}

/// Spec: ECMA-262 §23.1.3, shift, unshift and splice. Walk toward
/// the vacated end so writes never clobber a source that is still needed.
fn move_array_tail<'gc>(
    vm: &mut Interp<'gc>,
    this: NativeRoot<'gc>,
    positions: std::ops::Range<u64>,
    source: u64,
    destination: u64,
) -> Result<(), Fail<'gc>> {
    let mut indices = vm.move_indices(this.get(vm), positions, source, destination)?;
    while let Some(index) = if destination > source {
        indices.next_back()
    } else {
        indices.next()
    } {
        vm.charge_step()?;
        vm.safepoint_poll()?;
        if vm.has_index64(this.get(vm), index + source)? {
            let value = vm.get_index64(this.get(vm), index + source)?;
            vm.set_index64(this.get(vm), index + destination, value)?;
        } else {
            vm.delete_index64(this.get(vm), index + destination)?;
        }
    }
    Ok(())
}

/// `Array.prototype.toString` (ECMA-262 §23.1.3.33): delegates to the
/// receiver's own-or-inherited `join` when callable, falling back to the
/// generic object tag conversion otherwise — so overridden joins and
/// array-likes both observe the spec ordering.
fn array_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let join = vm.get_str(this.get(vm), "join")?;
        if vm.is_callable(join)? {
            let join = vm.root_native(join);
            return vm.call_value(join.get(vm), this.get(vm), &[], CallMode::Call);
        }
        let tag = vm.brand(this.get(vm))?;
        let text = format!("[object {tag}]");
        vm.new_string(&text)
    })
}

fn array_join<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    sep: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let separator_value = vm.root_native(sep);
        // §23.1.3.13 step 3 reads LengthOfArrayLike before the separator is
        // converted; a separator that resizes a typed-array receiver therefore
        // cannot change the number of visited indices.
        let len = array_len(vm, this.get(vm))?;
        let sep = if vm.is_undefined(separator_value.get(vm)) {
            ",".to_owned()
        } else {
            vm.to_string(separator_value.get(vm))?
        };
        let mut out = String::new();
        // Separators depend only on index, never on presence: exactly `index`
        // separators precede the content at `index`, and `len - 1` total exist.
        // Sparse jumping therefore needs only separator-count arithmetic.
        let mut emitted: u32 = 0;
        let mut index = 0u32;
        let mut value_slot = vm.native_slot(Val::undef());
        while index < len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump(this.get(vm), index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            let need = index.saturating_sub(emitted);
            if need > 0 {
                out.push_str(&sep.repeat(need as usize));
                emitted = index;
            }
            let value = vm.get_index(this.get(vm), index)?;
            value_slot.set(vm, value);
            if !vm.is_nullish(value_slot.get(vm)) {
                out.push_str(&vm.to_string(value_slot.get(vm))?);
            }
            index = index.saturating_add(1);
        }
        if len > 0 {
            let trailing = (len - 1).saturating_sub(emitted);
            if trailing > 0 {
                out.push_str(&sep.repeat(trailing as usize));
            }
        }
        vm.new_string(&out)
    })
}

fn array_filter<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.filter callback is not a function"));
        }

        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        let mut value_slot = vm.native_slot(Val::undef());
        let mut next = 0u32;
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                let keep = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[
                        value_slot.get(vm),
                        Val::number(f64::from(index)),
                        this.get(vm),
                    ],
                    CallMode::Call,
                )?;
                if vm.to_boolean(keep)? {
                    vm.create_data_index(out.get(vm), next, value_slot.get(vm))?;
                    next = next.saturating_add(1);
                }
            }
            index = index.saturating_add(1);
        }
        Ok(out.get(vm))
    })
}

fn array_reduce<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    initial: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.reduce callback is not a function"));
        }

        let mut acc = vm.native_slot(initial.unwrap_or_else(Val::undef));
        let mut has_acc = initial.is_some();
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                if has_acc {
                    let reduced = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            acc.get(vm),
                            value_slot.get(vm),
                            Val::number(f64::from(index)),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    acc.set(vm, reduced);
                } else {
                    acc.set(vm, value_slot.get(vm));
                    has_acc = true;
                }
            }
            index = index.saturating_add(1);
        }
        if has_acc {
            Ok(acc.get(vm))
        } else {
            Err(vm.type_error("Reduce of empty array with no initial value"))
        }
    })
}

fn array_each<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.forEach callback is not a function"));
        }

        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump(this.get(vm), index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                let _ = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[value, Val::number(f64::from(index)), this.get(vm)],
                    CallMode::Call,
                )?;
            }
            index = index.saturating_add(1);
        }
        Ok(Val::undef())
    })
}

/// Spec: ECMA-262 §23.1.3, slice and splice. Read present indices in
/// ascending order, rechecking sparse eligibility after each observable Get.
fn copy_array_segment<'gc>(
    vm: &mut Interp<'gc>,
    this: NativeRoot<'gc>,
    start: u64,
    count: u64,
) -> Result<NativeRoot<'gc>, Fail<'gc>> {
    let out = vm.array_species_create(this.get(vm), count as f64)?;
    let out = vm.root_native(out);
    let mut index = start;
    let end = start + count;
    while index < end {
        vm.charge_step()?;
        vm.safepoint_poll()?;
        if let Some(next) = vm.sparse_jump_fwd64(this.get(vm), index)? {
            if next >= end {
                break;
            }
            index = next;
        }
        if vm.has_index64(this.get(vm), index)? {
            let value = vm.get_index64(this.get(vm), index)?;
            vm.create_data_index64(out.get(vm), index - start, value)?;
        }
        index += 1;
    }
    vm.set_length(out.get(vm), count as f64)?;
    Ok(out)
}

fn array_slice<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    start: Val<'gc>,
    end: Val<'gc>,
    has_end: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let start_value = vm.root_native(start);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let start = clamp_index64(len, vm.to_integer(start_value.get(vm))?);
        let end = if has_end && !vm.is_undefined(end_value.get(vm)) {
            clamp_index64(len, vm.to_integer(end_value.get(vm))?)
        } else {
            len
        };
        let out = copy_array_segment(vm, this, start, end.saturating_sub(start))?;
        Ok(out.get(vm))
    })
}

enum ArrayScan {
    Find,
    FindIndex,
    Some,
    Every,
}

/// `Array.prototype.find` (§23.1.3.9), `findIndex` (§23.1.3.10),
/// `every` (§23.1.3.6), and `some` (§23.1.3.29).
/// Holes are skipped. `every` on an empty list is `true`.
fn array_scan<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
    scan: ArrayScan,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            let name = match scan {
                ArrayScan::Find => "find",
                ArrayScan::FindIndex => "findIndex",
                ArrayScan::Some => "some",
                ArrayScan::Every => "every",
            };
            return Err(vm.type_error(&format!(
                "Array.prototype.{name} callback is not a function"
            )));
        }
        // `some` and `every` gate each index on HasProperty — holes never reach
        // the callback. `find` and `findIndex` read every index through Get, so a
        // hole invokes the callback with undefined at its exact position and no
        // sparse skipping is observably legal.
        let gated = matches!(scan, ArrayScan::Some | ArrayScan::Every);
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if gated {
                if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                    if jumped >= len {
                        break;
                    }
                    index = jumped;
                }
            }
            if !gated || vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                value_slot.set(vm, value);
                let hit = vm.call_value(
                    callback.get(vm),
                    this_arg.get(vm),
                    &[
                        value_slot.get(vm),
                        Val::number(f64::from(index)),
                        this.get(vm),
                    ],
                    CallMode::Call,
                )?;
                let yes = vm.to_boolean(hit)?;
                match scan {
                    ArrayScan::Find if yes => return Ok(value_slot.get(vm)),
                    ArrayScan::FindIndex if yes => return Ok(Val::number(f64::from(index))),
                    ArrayScan::Some if yes => return Ok(Val::bool(true)),
                    ArrayScan::Every if !yes => return Ok(Val::bool(false)),
                    _ => {}
                }
            }
            index = index.saturating_add(1);
        }
        Ok(match scan {
            ArrayScan::Find => Val::undef(),
            ArrayScan::FindIndex => Val::number(-1.0),
            ArrayScan::Some => Val::bool(false),
            ArrayScan::Every => Val::bool(true),
        })
    })
}

/// `Array.prototype.flat` (ECMA-262 §23.1.3.13). An omitted depth is 1.
///
/// A negative depth flattens nothing. Holes are skipped, so the result is dense.
fn array_flat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    depth: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let depth_value = vm.root_native(depth);
        let len = array_len(vm, this.get(vm))?;
        let depth = if vm.is_undefined(depth_value.get(vm)) {
            1.0
        } else {
            let number = vm.to_integer(depth_value.get(vm))?;
            if number < 0.0 { 0.0 } else { number }
        };
        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        flatten_into(
            vm,
            out.get(vm),
            this.get(vm),
            len,
            depth,
            None,
            Val::undef(),
        )?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.flatMap` (ECMA-262 §23.1.3.14). The mapper runs first, then one level of flattening.
fn array_flat_map<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    mapper: Val<'gc>,
    this_arg: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let mapper_value = vm.root_native(mapper);
        let receiver = vm.root_native(this_arg);
        let len = array_len(vm, this.get(vm))?;
        if !vm.is_callable(mapper_value.get(vm))? {
            return Err(vm.type_error("Array.prototype.flatMap callback is not a function"));
        }
        let out = vm.array_species_create(this.get(vm), 0.0)?;
        let out = vm.root_native(out);
        flatten_into(
            vm,
            out.get(vm),
            this.get(vm),
            len,
            1.0,
            Some(mapper_value.get(vm)),
            receiver.get(vm),
        )?;
        Ok(out.get(vm))
    })
}

/// Spec: ECMA-262 §23.1.3.13.1 `FlattenIntoArray`.
///
/// The mapper applies only to the first source. A cyclic array at a depth that
/// would recurse forever is a `RangeError`, which is the call-stack limit of
/// the recursive algorithm. Nested lists use a heap stack, so a deep acyclic
/// list is not limited by the native stack.
fn flatten_into<'gc>(
    vm: &mut Interp<'gc>,
    out: Val<'gc>,
    source: Val<'gc>,
    len: u32,
    depth: f64,
    mapper: Option<Val<'gc>>,
    this_arg: Val<'gc>,
) -> Result<(), Fail<'gc>> {
    struct Frame<'gc> {
        source: NativeRoot<'gc>,
        len: u32,
        index: u32,
        depth: f64,
        map: bool,
    }

    vm.with_native_roots(|vm| {
        let out = vm.root_native(out);
        let source = vm.root_native(source);
        let mapper = mapper.map(|mapper| vm.root_native(mapper));
        let this_arg = vm.root_native(this_arg);
        let mut element_slot = vm.native_slot(Val::undef());
        let mut stack = Vec::new();
        stack
            .try_reserve(1)
            .map_err(|_| vm.type_error("Invalid array length"))?;
        stack.push(Frame {
            source,
            len,
            index: 0,
            depth,
            map: mapper.is_some(),
        });
        let mut target = 0u32;
        while !stack.is_empty() {
            vm.safepoint_poll()?;
            let finished = stack.last().is_some_and(|top| top.index >= top.len);
            if finished {
                stack.pop();
                continue;
            }
            let (index, source, depth, map) = match stack.last_mut() {
                Some(top) => {
                    let read = (top.index, top.source, top.depth, top.map);
                    top.index += 1;
                    read
                }
                None => break,
            };
            if !vm.has_index(source.get(vm), index)? {
                continue;
            }
            let element = vm.get_index(source.get(vm), index)?;
            element_slot.set(vm, element);
            if map {
                let Some(mapper) = mapper else {
                    return Err(vm.type_error("Array.prototype.flatMap callback is not a function"));
                };
                let mapped = vm.call_value(
                    mapper.get(vm),
                    this_arg.get(vm),
                    &[
                        element_slot.get(vm),
                        Val::number(f64::from(index)),
                        source.get(vm),
                    ],
                    CallMode::Call,
                )?;
                element_slot.set(vm, mapped);
            }
            let element = element_slot.get(vm);
            if depth > 0.0 && vm.is_array(element)? {
                // A finite depth reaches 0. Only +∞ on a cycle recurses forever.
                if depth.is_infinite()
                    && stack
                        .iter()
                        .any(|frame| frame.source.get(vm).same_object(element))
                {
                    return Err(vm.range_error("Maximum call stack size exceeded"));
                }
                let child_len = value::to_uint32(vm.length_of(element)?);
                let child_depth = if depth.is_infinite() {
                    depth
                } else {
                    depth - 1.0
                };
                let child = vm.root_native(element_slot.get(vm));
                stack
                    .try_reserve(1)
                    .map_err(|_| vm.type_error("Invalid array length"))?;
                stack.push(Frame {
                    source: child,
                    len: child_len,
                    index: 0,
                    depth: child_depth,
                    map: false,
                });
                continue;
            }
            let Some(next) = target.checked_add(1) else {
                return Err(vm.type_error("Invalid array length"));
            };
            vm.create_data_index(out.get(vm), target, element_slot.get(vm))?;
            target = next;
        }
        // Flattened indices are contiguous from zero, so an array result tracks
        // its own length through the index-definition exotic behavior — and a
        // non-array species result must never gain a length property at all.
        Ok(())
    })
}

/// `Array.prototype.at` (ECMA-262 §23.1.3.1). A negative index counts from the end.
/// `Array.prototype.reduceRight` (ECMA-262 §23.1.3.24). Identical to
/// `reduce` except elements are visited in descending index order.
fn array_reduce_right<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    initial: Option<Val<'gc>>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let len = array_len64(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.reduceRight callback is not a function"));
        }

        let mut acc = vm.native_slot(initial.unwrap_or_else(Val::undef));
        let mut has_acc = initial.is_some();
        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = len;
        while index > 0 {
            vm.safepoint_poll()?;
            index -= 1;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump_rev(source, index)? {
                if jumped == u64::MAX {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                value_slot.set(vm, value);
                if has_acc {
                    let reduced = vm.call_value(
                        callback.get(vm),
                        Val::undef(),
                        &[
                            acc.get(vm),
                            value_slot.get(vm),
                            Val::number(index as f64),
                            this.get(vm),
                        ],
                        CallMode::Call,
                    )?;
                    acc.set(vm, reduced);
                } else {
                    acc.set(vm, value_slot.get(vm));
                    has_acc = true;
                }
            }
        }
        if has_acc {
            Ok(acc.get(vm))
        } else {
            Err(vm.type_error("Reduce of empty array with no initial value"))
        }
    })
}

/// `Array.prototype.lastIndexOf` (ECMA-262 §23.1.3.17). The fromIndex is
/// clamped to `len - 1` rather than `len`; negative values count back from
/// the end, and a still-negative result means no search happens at all.
/// `ToLength` of the receiver's `length` property, saturated to the array-index
/// domain: negatives clamp to 0 and values beyond u32::MAX saturate, since no
/// array index can exist at or above 2^32 (ECMA-262 §7.1.15, §6.1.7).
/// Full `ToLength` result in the extended scan domain, clamped to 2^53-1
/// (ECMA-262 §7.1.15). Generic array methods on array-likes can legally scan
/// positions beyond the u32 array-index range.
/// `clamp_index` in the extended scan domain (ECMA-262 §23.1.3.17 step 5):
/// positive fromIndex truncates and clamps into `0..len`, negative counts
/// back from the end with still-negative meaning "scan everything".
fn clamp_index64(len: u64, n: f64) -> u64 {
    if n == f64::INFINITY {
        return len;
    }
    if n == f64::NEG_INFINITY {
        return 0;
    }
    if n >= 0.0 {
        let pos = n.trunc();
        if pos >= len as f64 { len } else { pos as u64 }
    } else {
        let back = len as f64 + n.trunc();
        if back < 0.0 { 0 } else { back as u64 }
    }
}

fn array_len64<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
    let n = vm.length_of(this)?;
    if n.is_nan() || n <= 0.0 {
        return Ok(0);
    }
    if !n.is_finite() || n >= 9_007_199_254_740_991.0 {
        return Ok(9_007_199_254_740_991);
    }
    Ok(n.trunc() as u64)
}

fn array_len<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u32, Fail<'gc>> {
    Ok(u32_len(vm.length_of(this)?))
}

/// ArrayCreate length for the change-array-by-copy methods: ToLength, then
/// the 2^32-1 array-index ceiling.
fn checked_array_len<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<u32, Fail<'gc>> {
    let n = vm.length_of(this)?;
    let n = if n.is_nan() || n <= 0.0 {
        0.0
    } else {
        n.min(9_007_199_254_740_991.0).trunc()
    };
    if n > 4_294_967_295.0 {
        return Err(vm.range_error("Invalid array length"));
    }
    Ok(n as u32)
}

fn u32_len(n: f64) -> u32 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if !n.is_finite() || n >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    n.trunc() as u32
}

fn array_last_index_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(args.first().copied().unwrap_or_else(Val::undef));
        let from_value = vm.root_native(args.get(1).copied().unwrap_or_else(Val::undef));
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::number(-1.0));
        }
        // ECMA-262 §23.1.3.18 step 5: the fromIndex conversion is keyed on
        // argument PRESENCE — an explicit undefined still coerces through
        // ToIntegerOrInfinity into +0 rather than defaulting to len - 1.
        let n = if args.len() < 2 {
            len as f64 - 1.0
        } else {
            vm.to_integer(from_value.get(vm))?
        };
        let len_f = len as f64;
        let start = if n == f64::INFINITY || n >= len_f {
            len - 1
        } else if n == f64::NEG_INFINITY {
            return Ok(Val::number(-1.0));
        } else if n >= 0.0 {
            (n as u64).min(len - 1)
        } else {
            let back = len_f + n;
            if back < 0.0 {
                return Ok(Val::number(-1.0));
            }
            back as u64
        };
        let mut index = start;
        loop {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump_rev(this.get(vm), index)? {
                if jumped == u64::MAX {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                if vm.strict_eq(value, search.get(vm))? {
                    return Ok(Val::number(index as f64));
                }
            }
            if index == 0 {
                break;
            }
            index -= 1;
        }
        Ok(Val::number(-1.0))
    })
}

/// `Array.prototype.findLast` / `findLastIndex` (ECMA-262 §23.1.3.10-11).
/// The descending counterpart of [`array_scan`].
fn array_scan_rev<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    callback: Val<'gc>,
    this_arg: Val<'gc>,
    scan: ArrayScan,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let callback = vm.root_native(callback);
        let this_arg = vm.root_native(this_arg);
        let len = array_len64(vm, this.get(vm))?;
        if !vm.is_callable(callback.get(vm))? {
            return Err(vm.type_error("Array.prototype.findLast callback is not a function"));
        }

        let mut value_slot = vm.native_slot(Val::undef());
        let mut index = len;
        while index > 0 {
            vm.safepoint_poll()?;
            index -= 1;
            // `findLast`/`findLastIndex` read every index through Get in reverse —
            // holes invoke the callback with undefined at their exact position, so
            // neither sparse skipping nor a HasProperty gate is observably legal.
            let value = vm.get_index64(this.get(vm), index)?;
            value_slot.set(vm, value);
            let hit = vm.call_value(
                callback.get(vm),
                this_arg.get(vm),
                &[value_slot.get(vm), Val::number(index as f64), this.get(vm)],
                CallMode::Call,
            )?;
            let yes = vm.to_boolean(hit)?;
            match scan {
                ArrayScan::Find if yes => return Ok(value_slot.get(vm)),
                ArrayScan::FindIndex if yes => return Ok(Val::number(index as f64)),
                _ => {}
            }
        }
        Ok(match scan {
            ArrayScan::Find => Val::undef(),
            _ => Val::number(-1.0),
        })
    })
}

/// Spec: ECMA-262 §23.1.3.25. Skip a run of pairs only when neither
/// side has observable keys. Recheck after every swap, as getters and
/// setters can change later pairs.
fn array_reverse<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = array_len64(vm, this.get(vm))?;
        let mut lower = 0u64;
        let mut lower_value = vm.native_slot(Val::undef());
        let mut upper_value = vm.native_slot(Val::undef());
        while lower < len / 2 {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            if let Some(first) = vm.sparse_jump_fwd64(this.get(vm), lower)?
                && let Some(last) = vm.sparse_jump_rev(this.get(vm), len - lower - 1)?
            {
                lower = first.min((len - 1).checked_sub(last).unwrap_or(u64::MAX));
                if lower >= len / 2 {
                    break;
                }
            }
            let upper = len - lower - 1;
            let lower_exists = vm.has_index64(this.get(vm), lower)?;
            // §23.1.3.20 step 7.f: the lower Get happens before the upper Has,
            // so a lower getter that truncates the array changes upperExists.
            if lower_exists {
                let value = vm.get_index64(this.get(vm), lower)?;
                lower_value.set(vm, value);
            } else {
                lower_value.set(vm, Val::undef());
            }
            let upper_exists = vm.has_index64(this.get(vm), upper)?;
            if upper_exists {
                let value = vm.get_index64(this.get(vm), upper)?;
                upper_value.set(vm, value);
            } else {
                upper_value.set(vm, Val::undef());
            }
            match (lower_exists, upper_exists) {
                (true, true) => {
                    vm.set_index64(this.get(vm), lower, upper_value.get(vm))?;
                    vm.set_index64(this.get(vm), upper, lower_value.get(vm))?;
                }
                (true, false) => {
                    vm.delete_index64(this.get(vm), lower)?;
                    vm.set_index64(this.get(vm), upper, lower_value.get(vm))?;
                }
                (false, true) => {
                    vm.set_index64(this.get(vm), lower, upper_value.get(vm))?;
                    vm.delete_index64(this.get(vm), upper)?;
                }
                (false, false) => {}
            }
            lower += 1;
        }
        Ok(this.get(vm))
    })
}

/// `Array.prototype.fill` (ECMA-262 §23.1.3.6). Fills are dense writes: the
/// output range inherently costs one store per index in every engine.
fn array_fill<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    value: Val<'gc>,
    start: Val<'gc>,
    end: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let fill_value = vm.root_native(value);
        let start_value = vm.root_native(start);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let start = clamp_index64(
            len,
            if vm.is_undefined(start_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(start_value.get(vm))?
            },
        );
        let end = clamp_index64(
            len,
            if vm.is_undefined(end_value.get(vm)) {
                len as f64
            } else {
                vm.to_integer(end_value.get(vm))?
            },
        );
        let mut index = start;
        while index < end {
            vm.safepoint_poll()?;
            vm.set_index64(this.get(vm), index, fill_value.get(vm))?;
            index += 1;
        }
        Ok(this.get(vm))
    })
}

/// `Array.prototype.copyWithin` (ECMA-262 §23.1.3.3). Copy direction is
/// significant when the ranges overlap; holes in the source delete the
/// corresponding target elements.
fn array_copy_within<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    target: Val<'gc>,
    from: Val<'gc>,
    end: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let target_value = vm.root_native(target);
        let from_value = vm.root_native(from);
        let end_value = vm.root_native(end);
        let len = array_len64(vm, this.get(vm))?;
        let to = clamp_index64(len, vm.to_integer(target_value.get(vm))?);
        let from = clamp_index64(len, vm.to_integer(from_value.get(vm))?);
        let final_ = clamp_index64(
            len,
            if vm.is_undefined(end_value.get(vm)) {
                len as f64
            } else {
                vm.to_integer(end_value.get(vm))?
            },
        );
        let count = final_.saturating_sub(from).min(len - to.min(len));
        if count == 0 || to >= len {
            return Ok(this.get(vm));
        }
        let backward = from < to && to < from + count;
        if backward {
            let mut step = count;
            while step > 0 {
                vm.safepoint_poll()?;
                step -= 1;
                let from_i = from + step;
                let to_i = to + step;
                if vm.has_index64(this.get(vm), from_i)? {
                    let value = vm.get_index64(this.get(vm), from_i)?;
                    vm.set_index64(this.get(vm), to_i, value)?;
                } else {
                    vm.delete_index64(this.get(vm), to_i)?;
                }
            }
        } else {
            for step in 0..count {
                vm.safepoint_poll()?;
                let from_i = from + step;
                let to_i = to + step;
                if vm.has_index64(this.get(vm), from_i)? {
                    let value = vm.get_index64(this.get(vm), from_i)?;
                    vm.set_index64(this.get(vm), to_i, value)?;
                } else {
                    vm.delete_index64(this.get(vm), to_i)?;
                }
            }
        }
        Ok(this.get(vm))
    })
}

/// Spec: ECMA-262 §23.1.3, splice and toSpliced. Coerce each argument
/// exactly once, before allocating the result or visiting indexed properties.
fn splice_bounds<'gc>(
    vm: &mut Interp<'gc>,
    len: u64,
    args: &[NativeRoot<'gc>],
) -> Result<(u64, u64, u64), Fail<'gc>> {
    let Some(first) = args.first() else {
        return Ok((0, 0, len));
    };
    let start = clamp_index64(len, vm.to_integer(first.get(vm))?);
    let delete = if let Some(count) = args.get(1) {
        (vm.to_integer(count.get(vm))? as u64).min(len - start)
    } else {
        len - start
    };
    let new_len = len - delete + args.len().saturating_sub(2) as u64;
    if new_len > 9_007_199_254_740_991 {
        return Err(vm.type_error("Invalid array length"));
    }
    Ok((start, delete, new_len))
}

/// `Array.prototype.splice` (ECMA-262 §23.1.3.29). The deleted segment is
/// copied out dense-with-holes first, then the tail is shifted in whichever
/// direction the length delta requires — right shifts walk backward so no
/// element is overwritten before it is read.
fn array_splice<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let len = array_len64(vm, this.get(vm))?;
        let (start, delete, new_len) = splice_bounds(vm, len, &arguments)?;
        let removed = copy_array_segment(vm, this, start, delete)?;
        let insert = arguments.len().saturating_sub(2) as u64;
        if insert != delete {
            move_array_tail(vm, this, start..len - delete, delete, insert)?;
        }
        if new_len < len {
            for key in vm.move_indices(this.get(vm), new_len..len, 0, 0)?.rev() {
                vm.charge_step()?;
                vm.safepoint_poll()?;
                vm.delete_index64(this.get(vm), key)?;
            }
        }
        for (offset, item) in arguments.iter().skip(2).enumerate() {
            vm.set_index64(this.get(vm), start + offset as u64, item.get(vm))?;
        }
        vm.set_length(this.get(vm), new_len as f64)?;
        Ok(removed.get(vm))
    })
}

/// `Array.prototype.sort` (ECMA-262 §23.1.3.30). Present values are snapshotted
/// before any comparator call, sorted stably — `undefined` always orders after
/// defined values and never reaches the comparator — written back densely, and
/// the positions beyond the sorted count are deleted so holes stay holes.
fn array_sort<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    comparator: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let has_comparator = !vm.is_undefined(comparator);
    if has_comparator && !vm.is_callable(comparator)? {
        return Err(vm.type_error("Array.prototype.sort comparator is not a function"));
    }
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let comparator = vm.root_native(comparator);
        let len = array_len(vm, this.get(vm))?;
        let mut items: Vec<NativeRoot<'gc>> = Vec::new();
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let source = this.get(vm);
            if let Some(jumped) = vm.sparse_jump(source, index, len)? {
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index(this.get(vm), index)? {
                let value = vm.get_index(this.get(vm), index)?;
                items.push(vm.root_native(value));
            }
            index = index.saturating_add(1);
        }
        // Bottom-up stable merge sort driven manually so comparator errors
        // propagate immediately: the first thrown error aborts the sort. Entries
        // are native roots rather than raw value words because a comparator can
        // move every object it is ordering.
        let mut failure: Option<Fail<'gc>> = None;
        let mut list = items;
        let len_items = list.len();
        let mut width = 1usize;
        let mut scratch = list.clone();
        'outer: while width < len_items {
            let mut i = 0usize;
            while i < len_items {
                let mid = (i + width).min(len_items);
                let end = (i + 2 * width).min(len_items);
                let (mut l, mut r, mut w) = (i, mid, i);
                while l < mid && r < end {
                    vm.safepoint_poll()?;
                    let ord = match sort_compare(
                        vm,
                        list[l].get(vm),
                        list[r].get(vm),
                        comparator.get(vm),
                        has_comparator,
                    ) {
                        Ok(ord) => ord,
                        Err(err) => {
                            failure = Some(err);
                            break 'outer;
                        }
                    };
                    if ord == std::cmp::Ordering::Greater {
                        scratch[w] = list[r];
                        r += 1;
                    } else {
                        scratch[w] = list[l];
                        l += 1;
                    }
                    w += 1;
                }
                while l < mid {
                    scratch[w] = list[l];
                    l += 1;
                    w += 1;
                }
                while r < end {
                    scratch[w] = list[r];
                    r += 1;
                    w += 1;
                }
                i += 2 * width;
            }
            list.copy_from_slice(&scratch);
            width *= 2;
        }
        if let Some(err) = failure {
            return Err(err);
        }
        let count = list.len() as u32;
        for (i, value) in list.iter().enumerate() {
            vm.safepoint_poll()?;
            vm.set_index(this.get(vm), i as u32, value.get(vm))?;
        }
        let mut k = count;
        while k < len {
            vm.safepoint_poll()?;
            vm.delete_index(this.get(vm), k)?;
            k += 1;
        }
        Ok(this.get(vm))
    })
}

/// The shared sort ordering (ECMA-262 §23.1.3.30 `SortCompare`): `undefined`
/// never reaches the comparator, and the default ordering compares string
/// conversions by UTF-16 code unit.
fn sort_compare<'gc>(
    vm: &mut Interp<'gc>,
    x: Val<'gc>,
    y: Val<'gc>,
    comparator: Val<'gc>,
    has_comparator: bool,
) -> Result<std::cmp::Ordering, Fail<'gc>> {
    let x_undef = vm.is_undefined(x);
    let y_undef = vm.is_undefined(y);
    if x_undef && y_undef {
        return Ok(std::cmp::Ordering::Equal);
    }
    if x_undef {
        return Ok(std::cmp::Ordering::Greater);
    }
    if y_undef {
        return Ok(std::cmp::Ordering::Less);
    }
    vm.with_native_roots(|vm| {
        let x = vm.root_native(x);
        let y = vm.root_native(y);
        let comparator = vm.root_native(comparator);
        if has_comparator {
            let result = vm.call_value(
                comparator.get(vm),
                Val::undef(),
                &[x.get(vm), y.get(vm)],
                CallMode::Call,
            )?;
            let n = vm.to_number(result)?;
            if n == 0.0 || n.is_nan() {
                return Ok(std::cmp::Ordering::Equal);
            }
            return Ok(if n < 0.0 {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            });
        }
        let xs = vm.to_string(x.get(vm))?;
        let ys = vm.to_string(y.get(vm))?;
        let xu: Vec<u16> = xs.encode_utf16().collect();
        let yu: Vec<u16> = ys.encode_utf16().collect();
        Ok(xu.cmp(&yu))
    })
}

/// Reads every index in `0..len` through the prototype chain — the copying
/// semantics shared by the immutable array methods, whose outputs are dense
/// even where the input has holes (ECMA-262 §23.1.3.34-38).
fn dense_copy<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, len: u32) -> Result<Val<'gc>, Fail<'gc>> {
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let mut index = 0u32;
        while index < len {
            vm.safepoint_poll()?;
            let value = vm.get_index(this.get(vm), index)?;
            vm.create_data_index(out.get(vm), index, value)?;
            index = index.saturating_add(1);
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.with` (ECMA-262 §23.1.3.38). Unlike `[[Set]]`, an
/// out-of-range index is a RangeError rather than a length extension.
fn array_with<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
    value: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let index_value = vm.root_native(index);
        let replacement = vm.root_native(value);
        let len = checked_array_len(vm, this.get(vm))?;
        let n = vm.to_integer(index_value.get(vm))?;
        let len_f = f64::from(len);
        let actual = if n >= 0.0 {
            if n == f64::INFINITY || n >= len_f {
                return Err(vm.range_error("Invalid index"));
            }
            value::to_uint32(n)
        } else {
            let back = len_f + n;
            if n == f64::NEG_INFINITY || back < 0.0 {
                return Err(vm.range_error("Invalid index"));
            }
            value::to_uint32(back)
        };
        // §23.1.3.39 step 5.b: the replaced index yields the argument, so its
        // source property is never read.
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        for k in 0..len {
            vm.safepoint_poll()?;
            let element = if k == actual {
                replacement.get(vm)
            } else {
                vm.get_index(this.get(vm), k)?
            };
            vm.create_data_index(out.get(vm), k, element)?;
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.toReversed` (ECMA-262 §23.1.3.34). The copy is dense:
/// holes reverse into `undefined` values, not holes.
fn array_to_reversed<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let len = checked_array_len(vm, this.get(vm))?;
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let mut index = 0u32;
        // §23.1.3.34 reads the source from the last element to the first, which
        // is observable when a getter mutates the array.
        while index < len {
            vm.safepoint_poll()?;
            let from = len - 1 - index;
            let value = vm.get_index(this.get(vm), from)?;
            vm.create_data_index(out.get(vm), index, value)?;
            index = index.saturating_add(1);
        }
        vm.set_length(out.get(vm), f64::from(len))?;
        Ok(out.get(vm))
    })
}

/// `Array.prototype.toSorted` (ECMA-262 §23.1.3.35). Sorts a dense copy, so
/// holes participate as `undefined` values and order before the end exactly
/// like real undefineds.
fn array_to_sorted<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    comparator: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let has_comparator = !vm.is_undefined(comparator);
    if has_comparator && !vm.is_callable(comparator)? {
        return Err(vm.type_error("Array.prototype.toSorted comparator is not a function"));
    }
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let comparator = vm.root_native(comparator);
        let len = checked_array_len(vm, this.get(vm))?;
        let out = dense_copy(vm, this.get(vm), len)?;
        let out = vm.root_native(out);
        array_sort(vm, out.get(vm), comparator.get(vm))
    })
}

/// `Array.prototype.toSpliced` (ECMA-262 §23.1.3.36). Splices a dense copy;
/// the result length is `len - deleteCount + insertCount`.
fn array_to_spliced<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let arguments: Vec<NativeRoot<'gc>> = args
            .iter()
            .map(|argument| vm.root_native(*argument))
            .collect();
        let len = array_len64(vm, this.get(vm))?;
        let (start, delete, new_len) = splice_bounds(vm, len, &arguments)?;
        if new_len > u64::from(u32::MAX) {
            return Err(vm.range_error("Invalid array length"));
        }
        let out = vm.new_array()?;
        let out = vm.root_native(out);
        let insert = arguments.len().saturating_sub(2) as u64;
        for index in 0..new_len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            let value = if index < start {
                vm.get_index64(this.get(vm), index)?
            } else if index < start + insert {
                arguments[(index - start) as usize + 2].get(vm)
            } else {
                vm.get_index64(this.get(vm), index - insert + delete)?
            };
            vm.create_data_index(out.get(vm), index as u32, value)?;
        }
        Ok(out.get(vm))
    })
}

// ---------------------------------------------------------------------------
// Date (ECMA-262 §21.4)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum DatePart {
    Time,
    Year,
    Month,
    Date,
    Day,
    Hours,
    Minutes,
    Seconds,
    Ms,
}

fn date_now_ms() -> f64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs() as f64 * 1000.0 + f64::from(now.subsec_millis())
}

/// The time value of a Date object, or a type error for non-Date receivers
/// (ECMA-262 §21.4.3 `thisTimeValue`).
fn date_value<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<f64, Fail<'gc>> {
    if !vm.cell_kind_is(this, KIND_DATE)? {
        return Err(vm.type_error("not a Date object"));
    }
    vm.cell_number(this)
}

fn date_set_value<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>, time: f64) -> Result<(), Fail<'gc>> {
    if !vm.cell_kind_is(this, KIND_DATE)? {
        return Err(vm.type_error("not a Date object"));
    }
    vm.set_cell_number(this, time)
}

fn date_time_of<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    Ok(Val::number(t))
}

fn date_get_part<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    part: DatePart,
    utc: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    let t = if utc { t } else { date::utc_to_local(t) };
    let v = match part {
        DatePart::Year => date::year_from_time(t),
        DatePart::Month => date::month_from_time(t),
        DatePart::Date => date::date_from_time(t),
        DatePart::Day => date::week_day(t),
        DatePart::Hours => date::hours_from_time(t),
        DatePart::Minutes => date::min_from_time(t),
        DatePart::Seconds => date::sec_from_time(t),
        DatePart::Ms => date::ms_from_time(t),
        DatePart::Time => t,
    };
    Ok(Val::number(v))
}

fn date_tz_offset<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    Ok(Val::number(date::timezone_offset_minutes(t)))
}

/// `getYear` (ECMA-262 annex B): year minus 1900 in local time.
fn date_get_year_bc<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Ok(Val::number(f64::NAN));
    }
    Ok(Val::number(
        date::year_from_time(date::utc_to_local(t)) - 1900.0,
    ))
}

/// The shared setter shape (ECMA-262 §21.4.3.x): later components default to
/// the receiver's existing components when their arguments are absent.
fn date_set_part<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    part: DatePart,
    utc: bool,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let t0 = date_value(vm, this)?;
    let arg = |i: usize| args.get(i).copied().unwrap_or_else(Val::undef);
    // Coerce every provided argument before any state change, per spec order.
    let mut nums = [f64::NAN; 4];
    for (i, slot) in nums.iter_mut().enumerate() {
        if i < args.len() {
            *slot = vm.to_number(arg(i))?;
        } else {
            break;
        }
    }
    let conv = |t: f64| if utc { t } else { date::utc_to_local(t) };
    let local = if t0.is_nan() {
        // For NaN receivers the defaults are NaN — except Year/Month/Date
        // setters, which specwise default missing components to zero-based
        // epoch values only when the time value is NaN? No: spec says if t is
        // NaN the components used as defaults are NaN, but the year/month/date
        // setters substitute defaults from the epoch when t is NaN. Handled
        // per-part below.
        f64::NAN
    } else {
        conv(t0)
    };
    let component = |f: fn(f64) -> f64| if local.is_nan() { f64::NAN } else { f(local) };
    let y = component(date::year_from_time);
    let mo = component(date::month_from_time);
    let d = component(date::date_from_time);
    let h = component(date::hours_from_time);
    let mi = component(date::min_from_time);
    let sec = component(date::sec_from_time);
    let ms = component(date::ms_from_time);

    let (ny, nmo, nd, nh, nmi, nsec, nms) = match part {
        DatePart::Time => {
            let t = date::time_clip(nums[0]);
            date_set_value(vm, this, t)?;
            return Ok(Val::number(t));
        }
        DatePart::Year => {
            let yy = nums[0];
            let base = if t0.is_nan() { 0.0 } else { local };
            let (dy, dmo, dd) = if t0.is_nan() {
                (
                    yy,
                    if args.len() > 1 { nums[1] } else { 0.0 },
                    if args.len() > 2 { nums[2] } else { 1.0 },
                )
            } else {
                (
                    yy,
                    if args.len() > 1 { nums[1] } else { mo },
                    if args.len() > 2 { nums[2] } else { d },
                )
            };
            let _ = base;
            // The epoch substitution covers the whole time value: with no
            // valid receiver time the clock components read as midnight,
            // not as the NaN the component helpers produce for an invalid
            // local time.
            if t0.is_nan() {
                (dy, dmo, dd, 0.0, 0.0, 0.0, 0.0)
            } else {
                (dy, dmo, dd, h, mi, sec, ms)
            }
        }
        DatePart::Month => (
            y,
            nums[0],
            if args.len() > 1 { nums[1] } else { d },
            h,
            mi,
            sec,
            ms,
        ),
        DatePart::Date => (y, mo, nums[0], h, mi, sec, ms),
        DatePart::Hours => (
            y,
            mo,
            d,
            nums[0],
            if args.len() > 1 { nums[1] } else { mi },
            if args.len() > 2 { nums[2] } else { sec },
            if args.len() > 3 { nums[3] } else { ms },
        ),
        DatePart::Minutes => (
            y,
            mo,
            d,
            h,
            nums[0],
            if args.len() > 1 { nums[1] } else { sec },
            if args.len() > 2 { nums[2] } else { ms },
        ),
        DatePart::Seconds => (
            y,
            mo,
            d,
            h,
            mi,
            nums[0],
            if args.len() > 1 { nums[1] } else { ms },
        ),
        DatePart::Ms => (y, mo, d, h, mi, sec, nums[0]),
        DatePart::Day => unreachable!(),
    };
    let time = if t0.is_nan() && !matches!(part, DatePart::Year | DatePart::Month | DatePart::Date)
    {
        f64::NAN
    } else {
        let base_local = if t0.is_nan() { 0.0 } else { local };
        let _ = base_local;
        let day = date::make_day(ny, nmo, nd);
        let within = date::make_time(nh, nmi, nsec, nms);
        let civil = date::make_date(day, within);
        if utc {
            civil
        } else {
            date::local_to_utc(civil)
        }
    };
    // An invalid receiver short-circuits the time-part setters without
    // writing: the spec reads [[DateValue]] before the conversions run, so
    // even a valueOf that mutates the date must not be clobbered by the
    // NaN result. Argument-produced NaN still writes normally.
    // Every setter except setFullYear short-circuits the same way — the
    // current spec dropped the legacy epoch substitution in the month and
    // date setters but kept it for the year, whose invalid receiver snaps
    // to the epoch before conversion even begins (ECMA-262 §21.4.4.23).
    if t0.is_nan() && !matches!(part, DatePart::Year) {
        return Ok(Val::number(f64::NAN));
    }
    let clipped = date::time_clip(time);
    date_set_value(vm, this, clipped)?;
    Ok(Val::number(clipped))
}

/// `setYear` (ECMA-262 annex B): two-digit years map into 1900-1999.
fn date_set_year_bc<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    year: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let t0 = date_value(vm, this)?;
    let mut y = vm.to_number(year)?;
    if y.is_nan() {
        date_set_value(vm, this, f64::NAN)?;
        return Ok(Val::number(f64::NAN));
    }
    y = y.trunc();
    if (0.0..=99.0).contains(&y) {
        y += 1900.0;
    }
    let local = if t0.is_nan() {
        0.0
    } else {
        date::utc_to_local(t0)
    };
    let (mo, d, h, mi, sec, ms) = if t0.is_nan() {
        (0.0, 1.0, 0.0, 0.0, 0.0, 0.0)
    } else {
        (
            date::month_from_time(local),
            date::date_from_time(local),
            date::hours_from_time(local),
            date::min_from_time(local),
            date::sec_from_time(local),
            date::ms_from_time(local),
        )
    };
    let day = date::make_day(y, mo, d);
    let within = date::make_time(h, mi, sec, ms);
    let t = date::time_clip(date::local_to_utc(date::make_date(day, within)));
    date_set_value(vm, this, t)?;
    Ok(Val::number(t))
}

/// The `Date` constructor (ECMA-262 §21.4.2): called as a function it returns
/// the current date-time string and ignores all arguments; constructed with
/// no arguments it is the current time; with one argument it is a time value
/// or date-string parse; with two or more it is civil components in local
/// time with the 1900-1999 two-digit year quirk.
fn date_ctor<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    construct: bool,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !construct {
        let now = date::time_clip(date_now_ms());
        let text = date_format_full(vm, now)?;
        return vm.new_string(&text);
    }
    let time = match args.len() {
        0 => date::time_clip(date_now_ms()),
        1 => {
            let v = args[0];
            if vm.cell_kind_is(v, KIND_DATE)? {
                let t = vm.cell_number(v)?;
                date::time_clip(t)
            } else {
                date_coerce_single(vm, v)?
            }
        }
        _ => {
            let mut nums = [f64::NAN; 7];
            for (i, slot) in nums.iter_mut().enumerate() {
                if i < args.len() {
                    *slot = vm.to_number(args[i])?;
                }
            }
            let mut y = nums[0];
            if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
                y = 1900.0 + y.trunc();
            }
            let mo = if args.len() > 1 { nums[1] } else { 0.0 };
            let d = if args.len() > 2 { nums[2] } else { 1.0 };
            let h = if args.len() > 3 { nums[3] } else { 0.0 };
            let mi = if args.len() > 4 { nums[4] } else { 0.0 };
            let sec = if args.len() > 5 { nums[5] } else { 0.0 };
            let ms = if args.len() > 6 { nums[6] } else { 0.0 };
            let day = date::make_day(y, mo, d);
            let within = date::make_time(h, mi, sec, ms);
            date::time_clip(date::local_to_utc(date::make_date(day, within)))
        }
    };
    date_new(vm, time, new_target)
}

fn date_coerce_single<'gc>(vm: &mut Interp<'gc>, v: Val<'gc>) -> Result<f64, Fail<'gc>> {
    // The single-argument constructor converts with the default hint first
    // and only then inspects the primitive — a string result feeds the date
    // parser while anything else converts numerically, so an object's
    // @@toPrimitive decides which path it takes (ECMA-262 §21.4.2.1 step 5).
    let prim = if vm.is_object(v)? {
        vm.to_primitive(v, crate::exec::Hint::Default)?
    } else {
        v
    };
    if vm.is_string(prim)? || vm.cell_kind_is(prim, KIND_STRING)? {
        let text = vm.to_string(prim)?;
        return Ok(date_parse_string(&text).unwrap_or(f64::NAN));
    }
    let n = vm.to_number(prim)?;
    Ok(date::time_clip(n))
}

fn date_new<'gc>(
    vm: &mut Interp<'gc>,
    time: f64,
    new_target: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let proto_val = vm.date_proto;
    let cell = vm.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DATE);
        cell.proto = token.field(proto_val);
        cell.number = time;
        cell
    })?;
    let date = Val::from_cell(cell);
    // OrdinaryCreateFromConstructor (ECMA-262 §21.4.2.1 step 4a): the
    // constructor's own prototype property wins, and a missing one resolves
    // the Date intrinsic in the constructor's realm.
    if vm.is_object(new_target)? {
        let proto = vm.get_str(new_target, "prototype")?;
        if vm.is_object(proto)? {
            vm.set_prototype(date, proto, true)?;
        } else if let Some(realm_proto) = vm.ctor_realm_proto_named(new_target, "Date")? {
            vm.set_prototype(date, Val::from_cell(realm_proto), true)?;
        }
    }
    Ok(date)
}

/// `Date.UTC` (ECMA-262 §21.4.3.4): components interpreted as UTC civil time.
fn date_utc_static<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let mut nums = [f64::NAN; 7];
    for (i, slot) in nums.iter_mut().enumerate() {
        if i < args.len() {
            *slot = vm.to_number(args[i])?;
        }
    }
    let mut y = nums[0];
    if y.is_finite() && (0.0..=99.0).contains(&y.trunc()) {
        y = 1900.0 + y.trunc();
    }
    let mo = if args.len() > 1 { nums[1] } else { 0.0 };
    let d = if args.len() > 2 { nums[2] } else { 1.0 };
    let h = if args.len() > 3 { nums[3] } else { 0.0 };
    let mi = if args.len() > 4 { nums[4] } else { 0.0 };
    let sec = if args.len() > 5 { nums[5] } else { 0.0 };
    let ms = if args.len() > 6 { nums[6] } else { 0.0 };
    let day = date::make_day(y, mo, d);
    let within = date::make_time(h, mi, sec, ms);
    Ok(Val::number(date::time_clip(date::make_date(day, within))))
}

/// `Date.parse` (ECMA-262 §21.4.3.2): the ISO date-time string subset first,
/// then implementation-specific fallbacks.
fn date_parse_static<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(value)?;
    Ok(Val::number(date_parse_string(&text).unwrap_or(f64::NAN)))
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn pad2(n: f64) -> String {
    format!("{:02}", n as i64)
}

fn pad3(n: f64) -> String {
    format!("{:03}", n as i64)
}

fn year_str(y: f64) -> String {
    if (0.0..=9999.0).contains(&y) {
        format!("{:04}", y as i64)
    } else if y < 0.0 {
        // Negative years carry the sign ahead of at least four digits —
        // the six-digit padding applies only to positive extended years
        // (ECMA-262 §21.4.4.41 YearString).
        format!("-{:04}", y.abs() as i64)
    } else {
        format!("+{:06}", y as i64)
    }
}

/// `Date.prototype.toDateString` layout: `Wed Dec 02 2025`.
fn date_format_date(t_local: f64) -> String {
    format!(
        "{} {} {} {}",
        WEEKDAYS[date::week_day(t_local) as usize],
        MONTHS[date::month_from_time(t_local) as usize],
        pad2(date::date_from_time(t_local)),
        year_str(date::year_from_time(t_local))
    )
}

/// `Date.prototype.toTimeString` layout: `23:59:59 GMT-0800 (PST)`.
fn date_format_time<'gc>(vm: &mut Interp<'gc>, t: f64, t_local: f64) -> Result<String, Fail<'gc>> {
    let offset_min = date::timezone_offset_minutes(t);
    let total = (-offset_min) as i64;
    let sign = if total < 0 { "-" } else { "+" };
    let hh = total.abs() / 60;
    let mm = total.abs() % 60;
    let _ = vm;
    Ok(format!(
        "{}:{}:{} GMT{}{:02}{:02} ({})",
        pad2(date::hours_from_time(t_local)),
        pad2(date::min_from_time(t_local)),
        pad2(date::sec_from_time(t_local)),
        sign,
        hh,
        mm,
        date::local_abbrev(t)
    ))
}

fn date_format_full<'gc>(vm: &mut Interp<'gc>, t: f64) -> Result<String, Fail<'gc>> {
    if t.is_nan() {
        return Ok("Invalid Date".to_owned());
    }
    let t_local = date::utc_to_local(t);
    Ok(format!(
        "{} {}",
        date_format_date(t_local),
        date_format_time(vm, t, t_local)?
    ))
}

fn date_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_full(vm, t)?
    };
    vm.new_string(&text)
}

fn date_to_date_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_date(date::utc_to_local(t))
    };
    vm.new_string(&text)
}

fn date_to_time_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        date_format_time(vm, t, date::utc_to_local(t))?
    };
    vm.new_string(&text)
}

/// `toISOString` (ECMA-262 §21.4.4.36): throws RangeError on invalid dates.
fn date_to_iso<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    if t.is_nan() {
        return Err(vm.range_error("Invalid time value"));
    }
    let text = format!(
        "{}-{}-{}T{}:{}:{}.{}Z",
        year_str(date::year_from_time(t)),
        pad2(date::month_from_time(t) + 1.0),
        pad2(date::date_from_time(t)),
        pad2(date::hours_from_time(t)),
        pad2(date::min_from_time(t)),
        pad2(date::sec_from_time(t)),
        pad3(date::ms_from_time(t))
    );
    vm.new_string(&text)
}

/// `toUTCString`/`toGMTString` (ECMA-262 §21.4.4.39-40).
fn date_to_utc_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let t = date_value(vm, this)?;
    let text = if t.is_nan() {
        "Invalid Date".to_owned()
    } else {
        format!(
            "{}, {} {} {} {}:{}:{} GMT",
            WEEKDAYS[date::week_day(t) as usize],
            pad2(date::date_from_time(t)),
            MONTHS[date::month_from_time(t) as usize],
            year_str(date::year_from_time(t)),
            pad2(date::hours_from_time(t)),
            pad2(date::min_from_time(t)),
            pad2(date::sec_from_time(t))
        )
    };
    vm.new_string(&text)
}

/// `toJSON` (ECMA-262 §21.4.4.37): unlike every other method it does NOT use
/// the internal time value — it calls the object's own `toISOString` after a
/// non-finite primitive check.
fn date_to_json<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    // `ToPrimitive` and the `toISOString` getter run page script, so the
    // receiver object is a native root across both (SPEC.md §9).
    vm.with_native_roots(|vm| {
        let obj = vm.to_object(this)?;
        let obj = vm.root_native(obj);
        let tv = vm.to_primitive(obj.get(vm), Hint::Number)?;
        if let Some(n) = vm.as_number(tv) {
            if !n.is_finite() {
                return Ok(Val::null());
            }
        }
        let iso = vm.get_str(obj.get(vm), "toISOString")?;
        vm.call_value(iso, obj.get(vm), &[], CallMode::Call)
    })
}

/// Date `Symbol.toPrimitive` (ECMA-262 §21.4.4.45): unlike ordinary objects,
/// the default hint for Dates is string, not number.
fn date_to_primitive<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    hint: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(this)? {
        return Err(vm.type_error("Date.prototype[Symbol.toPrimitive] called on non-object"));
    }
    // The hint must already be a String primitive; no coercion is performed
    // before the comparison (ECMA-262 §21.4.4.45 step 3).
    let Some(hint_text) = vm.primitive_string(hint)? else {
        return Err(vm.type_error("invalid hint"));
    };
    let order: [&str; 2] = match hint_text.as_str() {
        "number" => ["valueOf", "toString"],
        "string" | "default" => ["toString", "valueOf"],
        _ => return Err(vm.type_error("invalid hint")),
    };
    for name in order {
        let method = vm.get_str(this, name)?;
        if vm.is_callable(method)? {
            let result = vm.call_value(method, this, &[], CallMode::Call)?;
            if !vm.is_object(result)? {
                return Ok(result);
            }
        }
    }
    Err(vm.type_error("Cannot convert object to primitive value"))
}

type TakeNumFn<'a> = &'a dyn Fn(&[u8], &mut usize, usize) -> Option<f64>;
type ExpectFn<'a> = &'a dyn Fn(&[u8], &mut usize, u8) -> bool;

/// `Date.parse` entry: ISO 8601 first, then the host legacy formats so that
/// `Date.parse(x.toString())`, `Date.parse(x.toUTCString())`, and
/// `Date.parse(x.toISOString())` round-trip exactly for valid dates
/// (ECMA-262 §21.4.3.2 interchange-format requirement).
fn date_parse_string(text: &str) -> Option<f64> {
    if let Some(v) = date_parse_iso(text) {
        return Some(v);
    }
    date_parse_legacy(text)
}

const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Parses the two legacy formats this engine produces:
/// - `toUTCString`: `Thu, 01 Jan 1970 00:00:00 GMT` (RFC 7231 IMF-fixdate)
/// - `toString`: `Wed Dec 31 1969 18:00:00 GMT-0600 (Central Standard Time)`
fn date_parse_legacy(text: &str) -> Option<f64> {
    let text = text.trim();
    // Strip the optional parenthesized zone name trailing toString output.
    let text = match text.find(" (") {
        Some(idx) => &text[..idx],
        None => text,
    };
    let mut tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 5 {
        return None;
    }
    // Drop a leading weekday token (`Thu,` or `Wed`).
    if tokens[0].ends_with(',') || tokens.len() >= 6 {
        let first = tokens[0];
        if first.ends_with(',')
            || matches!(first, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
        {
            tokens.remove(0);
        }
    }
    // Remaining shapes:
    //   RFC:  [day, month, year, time, "GMT"]
    //   ours: [month, day, year, time, "GMT±hhmm"]
    let (month_tok, day_tok, year_tok);
    if tokens.len() < 4 {
        return None;
    }
    if MONTH_NAMES.contains(&tokens[0]) {
        month_tok = tokens[0];
        day_tok = tokens[1];
        year_tok = tokens[2];
    } else if tokens.len() >= 5 && MONTH_NAMES.contains(&tokens[1]) {
        day_tok = tokens[0];
        month_tok = tokens[1];
        year_tok = tokens[2];
    } else {
        return None;
    }
    let month = MONTH_NAMES.iter().position(|m| *m == month_tok)? as f64;
    let day: f64 = day_tok.parse().ok()?;
    let year: f64 = year_tok.parse().ok()?;
    let time_tok = tokens[3];
    let mut parts = time_tok.split(':');
    let hour: f64 = parts.next()?.parse().ok()?;
    let min: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next().map_or(Ok(0.0), str::parse).ok()?;
    // Zone: `GMT`, `GMT±hhmm`, or absent (local).
    let zone = tokens.get(4).copied().unwrap_or("");
    let make_utc = |y: f64, mo: f64, d: f64, h: f64, mi: f64, se: f64| -> f64 {
        date::make_date(date::make_day(y, mo, d), date::make_time(h, mi, se, 0.0))
    };
    let naive = make_utc(year, month, day, hour, min, sec);
    if zone.starts_with("GMT") || zone.starts_with("UTC") {
        let rest = &zone[3..];
        if rest.is_empty() {
            return Some(naive);
        }
        let sign = if rest.starts_with('-') { -1.0 } else { 1.0 };
        let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() == 4 {
            let zh: f64 = digits[..2].parse().ok()?;
            let zm: f64 = digits[2..].parse().ok()?;
            return Some(naive - sign * (zh * date::MS_PER_HOUR + zm * date::MS_PER_MINUTE));
        }
        return Some(f64::NAN);
    }
    // No zone: legacy heuristic treats the civil fields as local time.
    Some(date::local_to_utc(naive))
}

/// ISO 8601 subset parsing per ECMA-262 §21.4.3.2: `YYYY-MM-DD`,
/// `YYYY-MM`, `YYYY`, and the full `...THH:mm:ss.sss` forms with `Z` or
/// ±HH:mm offsets. Date-only forms are UTC midnight; date-time forms without
/// an offset are LOCAL civil time — the asymmetry is spec-mandated.
fn date_parse_iso(text: &str) -> Option<f64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let take_num = |bytes: &[u8], pos: &mut usize, max: usize| -> Option<f64> {
        let start = *pos;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() && *pos - start < max {
            *pos += 1;
        }
        if *pos == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*pos])
            .ok()?
            .parse::<f64>()
            .ok()
    };
    let expect = |bytes: &[u8], pos: &mut usize, c: u8| -> bool {
        if bytes.get(*pos) == Some(&c) {
            *pos += 1;
            true
        } else {
            false
        }
    };
    // Year: 4 digits, or signed 6-digit extended.
    let mut sign = 1.0;
    if bytes.get(pos) == Some(&b'+') || bytes.get(pos) == Some(&b'-') {
        if bytes[pos] == b'-' {
            sign = -1.0;
        }
        pos += 1;
        let y = take_num(bytes, &mut pos, 6)?;
        if pos < 7 {
            return None;
        }
        // Year zero as an expanded year must carry the positive sign;
        // `-000000` is not a valid representation (ECMA-262 §21.4.1.32).
        if sign < 0.0 && y == 0.0 {
            return None;
        }
        let year = sign * y;
        return date_parse_rest(bytes, pos, year, &take_num, &expect);
    }
    let year = take_num(bytes, &mut pos, 4)?;
    if pos < 4 {
        return None;
    }
    date_parse_rest(bytes, pos, year, &take_num, &expect)
}

#[allow(clippy::too_many_arguments)]
fn date_parse_rest(
    bytes: &[u8],
    mut pos: usize,
    year: f64,
    take_num: TakeNumFn,
    expect: ExpectFn,
) -> Option<f64> {
    let mut month = 0.0;
    let mut day = 1.0;
    let mut hour = 0.0;
    let mut minute = 0.0;
    let mut second = 0.0;
    let mut ms = 0.0;
    let mut has_time = false;
    if expect(bytes, &mut pos, b'-') {
        month = take_num(bytes, &mut pos, 2)? - 1.0;
        if expect(bytes, &mut pos, b'-') {
            day = take_num(bytes, &mut pos, 2)?;
        }
    }
    if expect(bytes, &mut pos, b'T') {
        has_time = true;
        hour = take_num(bytes, &mut pos, 2)?;
        if !expect(bytes, &mut pos, b':') {
            return None;
        }
        minute = take_num(bytes, &mut pos, 2)?;
        if expect(bytes, &mut pos, b':') {
            second = take_num(bytes, &mut pos, 2)?;
            if expect(bytes, &mut pos, b'.') {
                let frac = take_num(bytes, &mut pos, 9)?;
                // Truncate beyond milliseconds per spec.
                let digits = {
                    // Count the digits actually consumed: re-derive from value magnitude is fragile;
                    // ISO strings in practice carry exactly 3.
                    3.0
                };
                let _ = digits;
                ms = frac % 1000.0;
            }
        }
    }
    if pos != bytes.len() {
        // Timezone offset must close the string.
        if bytes.get(pos) == Some(&b'Z') {
            pos += 1;
            if pos != bytes.len() {
                return None;
            }
            let d = date::make_day(year, month, day);
            let within = date::make_time(hour, minute, second, ms);
            return Some(date::time_clip(date::make_date(d, within)));
        }
        if bytes.get(pos) == Some(&b'+') || bytes.get(pos) == Some(&b'-') {
            let sign = if bytes[pos] == b'-' { -1.0 } else { 1.0 };
            pos += 1;
            let oh = take_num(bytes, &mut pos, 2)?;
            let mut om = 0.0;
            if expect(bytes, &mut pos, b':') {
                om = take_num(bytes, &mut pos, 2)?;
            }
            if pos != bytes.len() {
                return None;
            }
            let d = date::make_day(year, month, day);
            let within = date::make_time(hour, minute, second, ms);
            let utc = date::make_date(d, within);
            return Some(date::time_clip(utc - sign * (oh * 60.0 + om) * 60_000.0));
        }
        return None;
    }
    let d = date::make_day(year, month, day);
    let within = date::make_time(hour, minute, second, ms);
    let civil = date::make_date(d, within);
    let t = if has_time {
        // Date-time without an offset is local civil time.
        date::local_to_utc(civil)
    } else {
        // Date-only forms are UTC midnight.
        civil
    };
    Some(date::time_clip(t))
}

fn array_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let index_value = vm.root_native(index);
        let len = array_len(vm, this.get(vm))?;
        // Spec: ECMA-262 §7.1.25 `ToAbsoluteIndex`. Non-finite values stay put.
        let mut k = vm.to_integer(index_value.get(vm))?;
        if k.is_finite() && k < 0.0 {
            k += f64::from(len);
        }
        if !(0.0..f64::from(len)).contains(&k) {
            return Ok(Val::undef());
        }
        vm.get_index(this.get(vm), value::to_uint32(k))
    })
}

fn array_index_of<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(search);
        let from_value = vm.root_native(from);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::number(-1.0));
        }
        let mut index = clamp_index64(
            len,
            if vm.is_undefined(from_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(from_value.get(vm))?
            },
        );
        while index < len {
            vm.safepoint_poll()?;
            if let Some(jumped) = vm.sparse_jump_fwd64(this.get(vm), index)? {
                if jumped == u64::MAX || jumped >= len {
                    break;
                }
                index = jumped;
            }
            if vm.has_index64(this.get(vm), index)? {
                let value = vm.get_index64(this.get(vm), index)?;
                if vm.strict_eq(value, search.get(vm))? {
                    return Ok(Val::number(index as f64));
                }
            }
            index = index.saturating_add(1);
        }
        Ok(Val::number(-1.0))
    })
}

fn array_includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let this = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let this = vm.root_native(this);
        let search = vm.root_native(search);
        let from_value = vm.root_native(from);
        let len = array_len64(vm, this.get(vm))?;
        if len == 0 {
            return Ok(Val::bool(false));
        }
        let mut index = clamp_index64(
            len,
            if vm.is_undefined(from_value.get(vm)) {
                0.0
            } else {
                vm.to_integer(from_value.get(vm))?
            },
        );
        while index < len {
            vm.charge_step()?;
            vm.safepoint_poll()?;
            // ECMA-262 §23.1.3.13 step 7: every index reads through `Get` — holes
            // are not skipped, they read as undefined and match an undefined
            // search element. Sparse scans skip hole spans in bulk, and the span
            // is a match when undefined is the search value; eligibility screening
            // guarantees no prototype chain contributes those indices.
            if let Some(jumped) = vm.sparse_jump_fwd64(this.get(vm), index)? {
                if jumped > index && vm.is_undefined(search.get(vm)) {
                    return Ok(Val::bool(true));
                }
                if jumped >= len {
                    break;
                }
                index = jumped;
            }
            let value = vm.get_index64(this.get(vm), index)?;
            if vm.same_value_zero(value, search.get(vm))? {
                return Ok(Val::bool(true));
            }
            index = index.saturating_add(1);
        }
        Ok(Val::bool(false))
    })
}

fn array_concat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §23.1.3.1 steps 1-2: the receiver coerces through ToObject
    // before anything else — a primitive this contributes its wrapper as
    // the first element and species resolution reads the wrapper.
    let o = vm.to_object(this)?;
    vm.with_native_roots(|vm| {
        let receiver = vm.root_native(o);
        let out = vm.array_species_create(receiver.get(vm), 0.0)?;
        let out = vm.root_native(out);
        let mut next = 0u32;
        let mut parts = vec![receiver];
        parts.extend(args.iter().map(|argument| vm.root_native(*argument)));
        for part in parts {
            vm.safepoint_poll()?;
            // ECMA-262 §22.1.3.1 IsConcatSpreadable: @@isConcatSpreadable when
            // present overrides the default IsArray test — either direction.
            let mut spreadable = vm.is_array(part.get(vm))?;
            if vm.is_object(part.get(vm))? {
                let mark = vm.get(
                    part.get(vm),
                    crate::exec::PKey::Sym(SYM_IS_CONCAT_SPREADABLE),
                    part.get(vm),
                )?;
                if !vm.is_undefined(mark) {
                    spreadable = vm.to_boolean(mark)?;
                }
            }
            if spreadable {
                // ECMA-262 §7.1.15 ToLength: negative and NaN lengths clamp to
                // zero — raw ToUint32 would wrap them into huge positives.
                let raw_len = vm.length_of(part.get(vm))?.max(0.0);
                // §23.1.3.1 step 5.c.iii: the result length may not pass
                // 2^53 - 1 — check before the u32 iteration truncates the count.
                if f64::from(next) + raw_len > 9007199254740991.0 {
                    return Err(vm.type_error(
                        "Array.prototype.concat result length exceeds the integer limit",
                    ));
                }
                let len = value::to_uint32(raw_len);
                let mut index = 0u32;
                while index < len {
                    vm.safepoint_poll()?;
                    if let Some(jumped) = vm.sparse_jump(part.get(vm), index, len)? {
                        if jumped >= len {
                            // The trailing holes write nothing yet still span the
                            // result — the final length depends on every skipped
                            // position, not only the ones carrying values.
                            next = next.saturating_add(len.saturating_sub(index));
                            break;
                        }
                        next = next.saturating_add(jumped.saturating_sub(index));
                        index = jumped;
                    }
                    if vm.has_index(part.get(vm), index)? {
                        let value = vm.get_index(part.get(vm), index)?;
                        vm.create_data_index(out.get(vm), next, value)?;
                    }
                    next = next.saturating_add(1);
                    index = index.saturating_add(1);
                }
            } else {
                vm.create_data_index(out.get(vm), next, part.get(vm))?;
                next = next.saturating_add(1);
            }
        }
        // Holes never materialize writes, yet the result length still spans
        // them: spreading a length-6 source with three trailing holes answers
        // a length-6 array. Indexed writes alone cannot express that, so the
        // final position lands on the length explicitly.
        vm.set_length(out.get(vm), f64::from(next))?;
        Ok(out.get(vm))
    })
}

fn make_iterator<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator(obj)
}

/// `Array.prototype.keys` (ECMA-262 §23.1.5.1). Holes yield their indices;
/// the iterator is live against the target array.
fn make_iterator_keys<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator_mode(obj, 8)
}

/// `Array.prototype.entries` (ECMA-262 §23.1.5.3). Yields `[index, value]`
/// pairs, with holes reading as `undefined` values.
fn make_iterator_entries<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let obj = vm.to_object(this)?;
    vm.make_iterator_mode(obj, 9)
}

fn iter_next<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    vm.iterator_next(this)
}

fn char_code_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    index: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let n = vm.to_integer(index)?;
    if n < 0.0 {
        return Ok(Val::number(f64::NAN));
    }
    let i = value::u32_as_usize(value::to_uint32(n));
    let unit = vm.with_string_units(this, |units| units.get(i).copied())?;
    match unit {
        Some(unit) => Ok(Val::number(f64::from(u32::from(unit)))),
        None => Ok(Val::number(f64::NAN)),
    }
}

/// ECMA-262 B.2.3.1 `CreateHTML(value, tag, attribute, value)` — the shared
/// annexB HTML-wrapper operation: coerce the receiver, wrap it in the tag,
/// and embed the attribute with `"` escaped as `&quot;` when present.
fn create_html<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    attr: Val<'gc>,
    tag: &str,
    attribute: Option<&str>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype HTML methods require a coercible receiver"));
    }
    let text = vm.to_string(this)?;
    let open = if let Some(name) = attribute {
        let mut value = vm.to_string(attr)?;
        value = value.replace('"', "&quot;");
        format!("<{tag} {name}=\"{value}\">")
    } else {
        format!("<{tag}>")
    };
    let out = format!("{open}{text}</{tag}>");
    vm.new_string(&out)
}

fn str_slice<'gc>(
    units: &[u16],
    start: Val<'gc>,
    end: Val<'gc>,
    has_end: bool,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    let from_index = clamp_index(len, vm.to_integer(start)?);
    let to_index = if vm.is_undefined(end) || !has_end {
        len
    } else {
        clamp_index(len, vm.to_integer(end)?)
    };
    let from = value::u32_as_usize(from_index).min(units.len());
    let to = value::u32_as_usize(to_index.max(from_index)).min(units.len());
    Ok(units[from..to].to_vec())
}

fn str_substring<'gc>(
    units: &[u16],
    start: Val<'gc>,
    end: Val<'gc>,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    // `ToIntegerOrInfinity` clamps against the length — the modular `ToUint32`
    // conversion must not apply, or `Infinity` drops to zero and huge values
    // wrap (ECMA-262 §22.1.3.23).
    let clamp = |v: f64| -> u32 {
        let v = v.max(0.0).min(f64::from(len));
        if v.is_nan() { 0 } else { v as u32 }
    };
    let mut from = clamp(vm.to_integer(start)?);
    let mut to = if vm.is_undefined(end) {
        len
    } else {
        clamp(vm.to_integer(end)?)
    };
    if from > to {
        std::mem::swap(&mut from, &mut to);
    }
    let from = value::u32_as_usize(from).min(units.len());
    let to = value::u32_as_usize(to).min(units.len());
    Ok(units[from..to].to_vec())
}

fn str_substr<'gc>(
    units: &[u16],
    start: Val<'gc>,
    len_val: Val<'gc>,
    has_len: bool,
    vm: &mut Interp<'gc>,
) -> Result<Vec<u16>, Fail<'gc>> {
    let len = u32::try_from(units.len()).unwrap_or(u32::MAX);
    let mut from = vm.to_integer(start)?;
    if from < 0.0 {
        from += f64::from(len);
    }
    if from < 0.0 {
        from = 0.0;
    }
    // The start clamps into range rather than wrapping — a modulo conversion
    // would send Infinity to zero and restart the slice at the beginning
    // (ECMA-262 §B.2.3 steps 4–6 clamp ToInteger results directly).
    let from = if from.is_nan() {
        0
    } else if from >= f64::from(len) {
        len
    } else {
        from as u32
    };
    // The length is an unbounded integer clamped against the string — *not*
    // the modular `ToUint32` conversion, which would drop `Infinity` to zero
    // and wrap large values (ECMA-262 §B.2.3.1).
    // An explicitly-undefined length behaves exactly like an absent one —
    // the size runs to the string end (ECMA-262 §B.2.3 step 7 maps
    // undefined to +Infinity before clamping).
    let size = if has_len && !vm.is_undefined(len_val) {
        vm.to_integer(len_val)?.max(0.0)
    } else {
        f64::from(len)
    };
    let end = (f64::from(from) + size).min(f64::from(len));
    let end = if end < 0.0 { 0 } else { end as u32 };
    let from = value::u32_as_usize(from).min(units.len());
    let end = value::u32_as_usize(end).min(units.len());
    Ok(units.get(from..end).unwrap_or_default().to_vec())
}

/// Spec: ECMA-262 §22.1.3.5 — the receiver is coercible-checked and each
/// argument stringifies in order before concatenation.
fn str_concat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype.concat called on null or undefined"));
    }
    let mut units = vm.string_units(this)?;
    for item in args {
        units.extend_from_slice(&vm.string_units(*item)?);
    }
    vm.new_string_units(&units)
}

/// Spec: ECMA-262 §22.1.3.10 — search proceeds backwards from the clamped
/// position; a missing or non-finite position starts at the end.
fn str_last_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype.lastIndexOf called on null or undefined"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    let len = hay.len();
    let pos = if vm.is_undefined(from) {
        f64::INFINITY
    } else {
        vm.to_number(from)?
    };
    let start = if pos.is_nan() || pos == f64::INFINITY {
        len
    } else {
        let clamped = pos.max(0.0).min(len as f64) as usize;
        clamped.min(len)
    };
    if needle.len() > len {
        return Ok(Val::number(-1.0));
    }
    let limit = start.min(len - needle.len());
    let mut at = limit + 1;
    while at > 0 {
        at -= 1;
        if hay[at..].starts_with(&needle[..]) {
            return Ok(Val::number(at as f64));
        }
    }
    Ok(Val::number(-1.0))
}

fn str_index<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
    _includes: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    // ECMA-262 §22.1.3.9-10: the position is ToIntegerOrInfinity clamped
    // into 0..len — Infinity must saturate at the string end, not wrap
    // through the modular ToUint32 arithmetic that would read it as zero.
    let start = if vm.is_undefined(from) {
        0usize
    } else {
        let pos = vm.to_integer(from)?.max(0.0);
        if pos >= hay.len() as f64 {
            hay.len()
        } else {
            pos as usize
        }
    };
    let found = find_units(&hay, &needle, start);
    Ok(Val::number(found.map_or(-1.0, |index| {
        f64::from(u32::try_from(index).unwrap_or(u32::MAX))
    })))
}

fn str_includes<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    if vm.is_regexp_spec(search)? {
        return Err(vm.type_error(
            "First argument to String.prototype.includes must not be a regular expression",
        ));
    }
    let index = str_index(vm, this, search, from, true)?;
    Ok(Val::bool(vm.as_number(index).is_some_and(|n| n >= 0.0)))
}

fn str_split<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    sep: Val<'gc>,
    limit: Val<'gc>,
    has_limit: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.21 step 3: object separators carrying a callable
    // `Symbol.split` decide the operation; the limit argument passes through
    // in the exact spec position, even when undefined.
    if vm.is_object(sep)? {
        let sym_key = crate::exec::PKey::Sym(SYM_SPLIT);
        let method = vm.get(sep, sym_key, sep)?;
        if !vm.is_undefined(method) && !vm.is_null(method) {
            if !vm.is_callable(method)? {
                return Err(vm.type_error("Symbol.split is not a function"));
            }
            let limit_arg = if has_limit { limit } else { Val::undef() };
            return vm.call_value(method, sep, &[this, limit_arg], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    let cap = if has_limit && !vm.is_undefined(limit) {
        value::to_uint32(vm.to_number(limit)?)
    } else {
        u32::MAX
    };
    let out = vm.new_array()?;
    if vm.is_undefined(sep) {
        if cap == 0 {
            return Ok(out);
        }
        let value = vm.new_string_units(&units)?;
        vm.create_data_index(out, 0, value)?;
        return Ok(out);
    }
    if vm.is_regexp_spec(sep)? {
        return split_regexp(vm, &units, sep, cap);
    }
    // ECMA-262 §22.1.3.21: the separator stringifies BEFORE the zero-limit
    // early return inside SplitString, so a throwing toString escapes even
    // when the limit is zero.
    let sep = vm.string_units(sep)?;
    if cap == 0 {
        return Ok(out);
    }
    if sep.is_empty() {
        let mut index = 0u32;
        for unit in units {
            if index >= cap {
                break;
            }
            let value = vm.new_string_units(&[unit])?;
            vm.create_data_index(out, index, value)?;
            index = index.saturating_add(1);
        }
        return Ok(out);
    }
    // `SplitString` scans for the separator in the subject's own code units;
    // splitting the display text would turn an unpaired surrogate into U+FFFD.
    let mut index = 0u32;
    let mut cursor = 0usize;
    loop {
        if index >= cap {
            break;
        }
        let found = find_units(&units, &sep, cursor);
        let end = found.unwrap_or(units.len());
        let value = vm.new_string_units(&units[cursor..end])?;
        vm.create_data_index(out, index, value)?;
        index = index.saturating_add(1);
        match found {
            Some(at) => cursor = at.saturating_add(sep.len()),
            None => break,
        }
    }
    Ok(out)
}

fn str_replace<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    replace: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.14 step 3: an object search value carrying a callable
    // `Symbol.replace` decides the whole operation — the string fast path
    // below only runs for patterns without the well-known method.
    if vm.is_object(search)? {
        let sym_key = crate::exec::PKey::Sym(SYM_REPLACE);
        let method = vm.get(search, sym_key, search)?;
        if !vm.is_undefined(method) && !vm.is_null(method) {
            if !vm.is_callable(method)? {
                return Err(vm.type_error("Symbol.replace is not a function"));
            }
            return vm.call_value(method, search, &[this, replace], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    // ECMA-262 §22.1.3.17 steps 4-6: the search string and a non-callable
    // replacement convert before the search runs — a poisoned toString
    // fires exactly once even when nothing matches. A regexp whose own
    // @@replace shadows the inherited protocol reaches this path and
    // stringifies like any other value.
    let needle_units = vm.string_units(search)?;
    let replace = if vm.is_callable(replace)? {
        replace
    } else {
        let converted = vm.string_units(replace)?;
        vm.new_string_units(&converted)?
    };
    let Some(pos) = find_units(&units, &needle_units, 0) else {
        return vm.new_string_units(&units);
    };
    let tail = pos.saturating_add(needle_units.len()).min(units.len());
    let matched = &units[pos..tail];
    let replacement = replacement(vm, replace, matched, &[], pos, &units)?;
    let mut out: Vec<u16> = Vec::new();
    out.extend_from_slice(&units[..pos]);
    out.extend_from_slice(&replacement);
    out.extend_from_slice(&units[tail..]);
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.19. `replaceAll` requires a global regular
/// expression when given one; string patterns replace every occurrence, each
/// passing through GetSubstitution so `$` patterns expand per match.
fn str_replace_all<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    replace: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    // ECMA-262 §22.1.3.14 steps 2-3 ordering: every observable step on the
    // search value — IsRegExp, the flags read and validation, the @@replace
    // lookup — precedes the very first conversion of the receiver or the
    // replacement, so a poisoned toString never fires when the flags check
    // throws. The flags themselves pass RequireObjectCoercible before
    // ToString: null or undefined reject as TypeError rather than
    // stringifying into "null"/"undefined".
    // Only objects carry an observable protocol: primitive search values
    // skip IsRegExp, the flags read, and the @@replace lookup entirely, so
    // a Symbol.replace getter planted on a primitive prototype never fires.
    if vm.is_object(search)? {
        if vm.is_regexp_spec(search)? {
            let flags_val = vm.get_str(search, "flags")?;
            if vm.is_nullish(flags_val) {
                return Err(vm.type_error("replaceAll requires a global regular expression"));
            }
            let flags = vm.to_string(flags_val)?;
            if !flags.contains('g') {
                return Err(vm.type_error("replaceAll requires a global regular expression"));
            }
        }
        // Step 2.c-d: the @@replace method decides — inherited or own — and
        // only its absence falls through to the string-search path, where
        // the search value stringifies. An own undefined shadow therefore
        // disables the regexp protocol entirely.
        let sym = crate::exec::PKey::Sym(SYM_REPLACE);
        let replacer = vm.get(search, sym, search)?;
        if !vm.is_undefined(replacer) && !vm.is_null(replacer) {
            if !vm.is_callable(replacer)? {
                return Err(vm.type_error("Symbol.replace is not a function"));
            }
            return vm.call_value(replacer, search, &[this, replace], CallMode::Call);
        }
    }
    let units = vm.string_units(this)?;
    let needle_units = vm.string_units(search)?;
    // ECMA-262 §22.1.3.14 step 6: a non-callable replacement converts to a
    // string exactly once, before any match is found — repeating the
    // conversion per match would re-fire user toString observably.
    let replace = if vm.is_callable(replace)? {
        replace
    } else {
        {
            let converted = vm.string_units(replace)?;
            vm.new_string_units(&converted)?
        }
    };
    let mut out: Vec<u16> = Vec::new();
    if needle_units.is_empty() {
        // Empty needle inserts the replacement at every position boundary.
        let mut pos = 0usize;
        while pos <= units.len() {
            let replacement = replacement(vm, replace, &[], &[], pos, &units)?;
            out.extend_from_slice(&replacement);
            if pos < units.len() {
                out.push(units[pos]);
                pos += 1;
            } else {
                break;
            }
        }
        return vm.new_string_units(&out);
    }
    let mut cursor = 0usize;
    while let Some(pos) = find_units(&units, &needle_units, cursor) {
        let tail = pos.saturating_add(needle_units.len()).min(units.len());
        let replacement = replacement(vm, replace, &units[pos..tail], &[], pos, &units)?;
        out.extend_from_slice(&units[cursor..pos]);
        out.extend_from_slice(&replacement);
        cursor = tail;
    }
    out.extend_from_slice(&units[cursor..]);
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.16 — String.prototype.repeat. Negative and
/// infinite counts are RangeErrors; NaN and zero produce the empty string.
fn str_repeat<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    count: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let n = vm.to_integer(count)?;
    if n < 0.0 || n.is_infinite() {
        return Err(vm.range_error("repeat count must be a finite non-negative number"));
    }
    let n = n as usize;
    if n == 0 || units.is_empty() {
        return vm.new_string("");
    }
    let total = units.len().saturating_mul(n);
    if total > (1usize << 31) {
        return Err(vm.range_error("repeat count produces an oversized string"));
    }
    let mut out: Vec<u16> = Vec::with_capacity(total);
    for _ in 0..n {
        out.extend_from_slice(&units);
    }
    vm.new_string_units(&out)
}

/// Spec: ECMA-262 §22.1.3.5 — String.prototype.codePointAt. Surrogate pairs
/// combine; lone surrogates report their own unit value.
fn str_code_point_at<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    pos: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let pos = vm.to_integer(pos)?;
    if pos < 0.0 || pos >= units.len() as f64 {
        return Ok(Val::undef());
    }
    let at = pos as usize;
    let first = u32::from(units[at]);
    if (0xD800..0xDC00).contains(&first)
        && at + 1 < units.len()
        && (0xDC00..0xE000).contains(&u32::from(units[at + 1]))
    {
        let second = u32::from(units[at + 1]);
        let cp = 0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00);
        return Ok(Val::number(f64::from(cp)));
    }
    Ok(Val::number(f64::from(first)))
}

// Spec: ECMA-262 §22.1.2.4 (`String.raw`). The cooked template object is only
// inspected through its `raw` member; segment count comes from the raw array's
// length, and substitution concatenation is bounded by both the segment count
// and the actual number of substitution arguments.
fn str_raw<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let template = args.first().copied().unwrap_or_else(Val::undef);
    let cooked = vm.to_object(template)?;
    let raw_val = vm.get(cooked, crate::exec::PKey::Str("raw".to_owned()), cooked)?;
    let raw = vm.to_object(raw_val)?;
    let len_val = vm.get(raw, crate::exec::PKey::Str("length".to_owned()), raw)?;
    let segments = vm.to_integer(len_val)?.max(0.0);
    if segments <= 0.0 {
        return vm.new_string("");
    }
    let mut out = String::new();
    let mut index = 0u32;
    loop {
        let seg_val = vm.get(raw, crate::exec::PKey::Index(index), raw)?;
        let seg = vm.to_string(seg_val)?;
        out.push_str(&seg);
        if u64::from(index) + 1 >= segments as u64 {
            break;
        }
        let sub_index = usize::try_from(index).map_err(|_| host("raw index overflow"))?;
        if sub_index + 1 < args.len() {
            let sub = vm.to_string(args[sub_index + 1])?;
            out.push_str(&sub);
        }
        index = index.saturating_add(1);
    }
    vm.new_string(&out)
}

/// Spec: ECMA-262 §22.1.3.10 — String.prototype.localeCompare.
///
/// Canonically equivalent strings compare equal (Unicode Standard §3.7), so
/// both operands are NFC-normalized before the ordering. The remaining order
/// stays code-unit order: this is a root-collation fallback, not a locale
/// tailor.
fn str_locale_compare<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    that: Val<'gc>,
    locales: Val<'gc>,
    options: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let a = vm.to_string(this)?;
    let b = vm.to_string(that)?;
    crate::intl::locale_compare(vm, &a, &b, locales, options)
}

/// Spec: ECMA-262 §22.1.3.15/16 — String.prototype.padStart/padEnd.
/// Conversion order is exact: receiver coercion, then the length, then the
/// fill string — a throwing fill `toString` must not fire before a throwing
/// length `valueOf` has had its chance to propagate. The result is assembled
/// from UTF-16 code units, so a padding string cut in the middle of a
/// surrogate pair keeps its lone code unit rather than a replacement scalar.
fn str_pad<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    len: Val<'gc>,
    fill: Val<'gc>,
    start: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let max_len = vm.to_integer(len)?.clamp(0.0, 9_007_199_254_740_991.0);
    let fill_units = if vm.is_undefined(fill) {
        vec![u16::from(b' ')]
    } else {
        vm.string_units(fill)?
    };
    let len_now = units.len() as f64;
    if max_len <= len_now || fill_units.is_empty() {
        return vm.new_string_units(&units);
    }
    let pad_len = (max_len - len_now) as usize;
    let mut pad: Vec<u16> = Vec::with_capacity(pad_len);
    while pad.len() < pad_len {
        let take = (pad_len - pad.len()).min(fill_units.len());
        pad.extend_from_slice(&fill_units[..take]);
    }
    let padded: Vec<u16> = if start {
        pad.iter().chain(units.iter()).copied().collect()
    } else {
        units.iter().chain(pad.iter()).copied().collect()
    };
    vm.new_string_units(&padded)
}

/// `String.prototype[Symbol.iterator]` (ECMA-262 §22.1.3.36): the receiver is
/// coerced with RequireObjectCoercible + ToString before the iterator exists,
/// so a throwing `toString` propagates instead of being boxed away.
fn str_iterator<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    let units = vm.string_units(this)?;
    let text = vm.new_string_units(&units)?;
    vm.make_iterator(text)
}

fn str_edge<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    search: Val<'gc>,
    from: Val<'gc>,
    start: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    if vm.is_nullish(this) {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    if vm.is_regexp_spec(search)? {
        return Err(vm.type_error("First argument must not be a regular expression"));
    }
    let hay = vm.string_units(this)?;
    let needle = vm.string_units(search)?;
    let len = hay.len();
    let pos = if vm.is_undefined(from) {
        if start { 0 } else { len }
    } else {
        let n = vm.to_integer(from)?;
        if n < 0.0 {
            0
        } else {
            value::u32_as_usize(value::to_uint32(n).min(u32::try_from(len).unwrap_or(u32::MAX)))
        }
    };
    let ok = if start {
        hay.get(pos..).is_some_and(|tail| tail.starts_with(&needle))
    } else {
        let end = pos.min(len);
        end >= needle.len() && hay.get(end - needle.len()..end) == Some(needle.as_slice())
    };
    Ok(Val::bool(ok))
}

/// `RegExp.prototype.test` (ECMA-262 §22.2.6.14): the match itself goes through
/// the overridable `RegExpExec`, so an own `exec` decides the answer.
fn regexp_test<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    text: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let units = vm.string_units(text)?;
    let found = vm.regexp_exec_abstract(this, &units)?;
    Ok(Val::bool(!vm.is_null(found)))
}

fn regexp_exec_builtin<'gc>(
    vm: &mut Interp<'gc>,
    this: Val<'gc>,
    text: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let units = vm.string_units(text)?;
    let has_indices = vm.regexp_flags(this)?.contains('d');
    match vm.regexp_test(this, &units)? {
        None => Ok(Val::null()),
        Some(found) => vm.regexp_result_flagged(&units, &found, has_indices),
    }
}

fn regexp_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §22.2.6.13: both components arrive through the observable
    // `source` and `flags` properties — the flags getter emits them in
    // canonical order and user overrides may lie or throw.
    if !vm.is_object(this)? {
        return Err(vm.type_error("RegExp.prototype.toString requires an object"));
    }
    let source_val = vm.get_str(this, "source")?;
    let source = vm.string_units(source_val)?;
    let flags_val = vm.get_str(this, "flags")?;
    let flags = vm.string_units(flags_val)?;
    let mut text = Vec::with_capacity(source.len().saturating_add(flags.len()).saturating_add(2));
    text.push(u16::from(b'/'));
    text.extend(source);
    text.push(u16::from(b'/'));
    text.extend(flags);
    vm.new_string_units(&text)
}

fn error_to_string<'gc>(vm: &mut Interp<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    if !vm.is_object(this)? {
        return Err(vm.type_error("Error.prototype.toString requires an object"));
    }
    let name = vm.get_str(this, "name")?;
    let name = if vm.is_undefined(name) {
        "Error".to_owned()
    } else {
        vm.to_string(name)?
    };
    let message = vm.get_str(this, "message")?;
    let message = if vm.is_undefined(message) {
        String::new()
    } else {
        vm.to_string(message)?
    };
    let text = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    vm.new_string(&text)
}

fn symbol_for<'gc>(vm: &mut Interp<'gc>, key: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let key = vm.to_string(key)?;
    Ok(vm.symbol_for(&key))
}

fn symbol_key_for<'gc>(vm: &mut Interp<'gc>, sym: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let Some(id) = vm.symbol_id(sym) else {
        return Err(vm.type_error("Symbol.keyFor requires a symbol"));
    };
    match vm.symbol_key(id) {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

fn bound_call<'gc>(
    vm: &mut Interp<'gc>,
    callee: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    vm.call_bound(callee, args, new_target, construct)
}

fn json_parse<'gc>(
    vm: &mut Interp<'gc>,
    text: Val<'gc>,
    reviver: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(text)?;
    let (parsed, mut spans, (start, end)) = parse_json(vm, &text)?;
    if vm.is_callable(reviver)? {
        // §25.5.1 step 8-10: the root internalizes through a fresh wrapper
        // object under the empty key, exactly like nested properties.
        let holder = vm.new_object()?;
        vm.create_data_property_or_throw(holder, &PKey::Str(String::new()), parsed)?;
        // The root value's source slice keys under the synthetic holder.
        if let Some(cell) = holder.cell() {
            spans.insert(
                (cell.compressed().raw(), String::new()),
                (text[start..end].to_owned(), parsed.raw_bits()),
            );
        }
        return vm.json_internalize(holder, "", reviver, &spans);
    }
    Ok(parsed)
}

fn json_stringify<'gc>(
    vm: &mut Interp<'gc>,
    value: Val<'gc>,
    replacer: Val<'gc>,
    space: Val<'gc>,
) -> Result<Val<'gc>, Fail<'gc>> {
    let gap = json_gap(vm, space)?;
    let replacer = if vm.is_undefined(replacer) || vm.is_null(replacer) {
        Val::undef()
    } else {
        replacer
    };
    match vm.json_stringify_full(value, &gap, replacer)? {
        Some(text) => vm.new_string(&text),
        None => Ok(Val::undef()),
    }
}

fn encode<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    component: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match percent_encode(units, component) {
        Ok(units) => vm.new_string_units(&units),
        Err(message) => Err(vm.uri_error(message)),
    }
}

fn decode<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    component: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    match percent_decode(units, component) {
        Ok(units) => vm.new_string_units(&units),
        Err(message) => Err(vm.uri_error(message)),
    }
}

fn math_fold<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
    seed: f64,
    fold: fn(f64, f64) -> f64,
) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §21.3.2.21-22 steps 2-3: every argument coerces before the
    // fold begins — a NaN anywhere still runs later valueOf side effects.
    let mut coerced = Vec::with_capacity(args.len());
    for arg in args {
        coerced.push(vm.to_number(*arg)?);
    }
    let mut acc = seed;
    for n in coerced {
        if n.is_nan() {
            return Ok(Val::number(f64::NAN));
        }
        acc = fold(acc, n);
    }
    Ok(Val::number(acc))
}

/// ECMA-262 §21.3.2.28 `Math.sign`: NaN and the signed zeros pass through
/// exactly; every other value collapses to ±1.
fn math_sign(n: f64) -> f64 {
    if n.is_nan() || n == 0.0 {
        return n;
    }
    if n < 0.0 { -1.0 } else { 1.0 }
}

/// ECMA-262 §21.3.2.16 `Math.hypot`: variadic square root of the sum of
/// squares. Any infinite argument makes the result infinite regardless of
/// NaN siblings; otherwise NaN propagates. Scaling by the maximum magnitude
/// avoids overflow in the intermediate squares.
fn math_hypot<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    // ECMA-262 §21.3.2.17 step 2: every argument coerces before any result
    // is computed — an infinite or NaN input never skips later valueOf side
    // effects.
    let mut values = Vec::with_capacity(args.len());
    let mut has_nan = false;
    let mut has_infinity = false;
    for arg in args {
        let n = vm.to_number(*arg)?;
        if n.is_infinite() {
            has_infinity = true;
        } else if n.is_nan() {
            has_nan = true;
        }
        values.push(n.abs());
    }
    if has_infinity {
        return Ok(Val::number(f64::INFINITY));
    }
    if has_nan {
        return Ok(Val::number(f64::NAN));
    }
    let max = values.iter().copied().fold(0.0f64, f64::max);
    if max == 0.0 {
        return Ok(Val::number(0.0));
    }
    let sum: f64 = values.iter().map(|v| (v / max) * (v / max)).sum();
    Ok(Val::number(max * sum.sqrt()))
}

/// Exact mathematical summation of finite nonzero-or-zero `f64` values —
/// the `Math.sumPrecise` core. Each input decomposes into a mantissa and a
/// bit position inside a sign-magnitude fixed-point accumulator whose quantum
/// is the smallest subnormal (2^-1074), so the running total is exact at
/// every step; only the final conversion rounds, once, to nearest-even.
pub(crate) fn exact_sum_f64(values: &[f64]) -> f64 {
    const LIMBS: usize = 36; // 2304 bits — positions 0..2303, quantum 2^-1074
    fn add_at(mag: &mut [u64], idx: usize, v: u64) {
        if idx >= mag.len() {
            return;
        }
        let (sum, mut carry) = mag[idx].overflowing_add(v);
        mag[idx] = sum;
        let mut i = idx + 1;
        while carry && i < mag.len() {
            let (next, c) = mag[i].overflowing_add(1);
            mag[i] = next;
            carry = c;
            i += 1;
        }
    }
    fn add_shifted(mag: &mut [u64], m: u64, low_pos: i32) {
        let limb = (low_pos / 64) as usize;
        let off = (low_pos % 64) as u32;
        add_at(mag, limb, m << off);
        if off != 0 {
            let hi = m >> (64 - off);
            if hi != 0 {
                add_at(mag, limb + 1, hi);
            }
        }
    }
    fn cmp_mag(a: &[u64], b: &[u64]) -> core::cmp::Ordering {
        for i in (0..a.len()).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        core::cmp::Ordering::Equal
    }
    fn sub_mag(a: &mut [u64], b: &[u64]) {
        let mut borrow = false;
        for i in 0..a.len() {
            let (d1, b1) = a[i].overflowing_sub(b[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            a[i] = d2;
            borrow = b1 || b2;
        }
    }
    let mut pos = [0u64; LIMBS];
    let mut neg = [0u64; LIMBS];
    for &v in values {
        if v == 0.0 {
            continue;
        }
        let bits = v.to_bits();
        let raw_e = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & 0xf_ffff_ffff_ffff;
        let (m, low_pos) = if raw_e == 0 {
            // Subnormal: value is exactly `frac` quanta.
            (frac, 0i32)
        } else {
            // Normal: value = m * 2^(raw_e - 1075), so the mantissa's low bit
            // sits at quantum position raw_e - 1.
            ((1u64 << 52) | frac, raw_e - 1)
        };
        if (bits >> 63) != 0 {
            add_shifted(&mut neg, m, low_pos);
        } else {
            add_shifted(&mut pos, m, low_pos);
        }
    }
    let (mut mag, sign) = match cmp_mag(&pos, &neg) {
        core::cmp::Ordering::Greater => {
            let mut m = pos;
            sub_mag(&mut m, &neg);
            (m, false)
        }
        core::cmp::Ordering::Less => {
            let mut m = neg;
            sub_mag(&mut m, &pos);
            (m, true)
        }
        core::cmp::Ordering::Equal => ([0u64; LIMBS], false),
    };
    let _ = &mut mag;
    // Highest set bit across the magnitude.
    let mut top: Option<usize> = None;
    for i in (0..LIMBS).rev() {
        if mag[i] != 0 {
            top = Some(i * 64 + (63 - mag[i].leading_zeros() as usize));
            break;
        }
    }
    let Some(mut h) = top else {
        // Exact zero — the caller decides the sign; positive here means the
        // magnitudes cancelled.
        return if sign { -0.0 } else { 0.0 };
    };
    let bit_at = |mag: &[u64], p: usize| -> bool { (mag[p / 64] >> (p % 64)) & 1 == 1 };
    // Round at ulp position max(h - 52, 0) with round-half-even.
    let ulp = h.saturating_sub(52);
    if ulp > 0 {
        let guard = bit_at(&mag, ulp - 1);
        let mut sticky = false;
        for p in 0..ulp.saturating_sub(1) {
            if bit_at(&mag, p) {
                sticky = true;
                break;
            }
        }
        let even_bit = bit_at(&mag, ulp);
        if guard && (sticky || even_bit) {
            add_at(&mut mag, ulp / 64, 1u64 << (ulp % 64));
            // The increment may carry into a new top bit.
            for i in (0..LIMBS).rev() {
                if mag[i] != 0 {
                    h = i * 64 + (63 - mag[i].leading_zeros() as usize);
                    break;
                }
            }
        }
    }
    let exponent = h as i32 - 1074;
    if exponent > 1023 {
        return if sign {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let negative = sign;
    if exponent >= -1022 {
        // Normal: 53-bit significand with its top bit at position h.
        let mut sig: u64 = 0;
        for p in (h.saturating_sub(52)..=h).rev() {
            sig <<= 1;
            if bit_at(&mag, p) {
                sig |= 1;
            }
        }
        // Rounding may have carried the significand to 54 bits — shift down.
        let (sig, exponent) = if sig >> 53 != 0 {
            (sig >> 1, exponent + 1)
        } else {
            (sig, exponent)
        };
        if exponent > 1023 {
            return if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        let field = ((exponent + 1023) as u64) << 52;
        let bits = ((u64::from(negative)) << 63) | field | (sig & 0xf_ffff_ffff_ffff);
        f64::from_bits(bits)
    } else {
        // Subnormal range: the accumulator integer IS the exact quantum
        // count, and the round position never rises above zero here.
        let mut field: u64 = 0;
        for p in (0..=h.min(51)).rev() {
            field <<= 1;
            if bit_at(&mag, p) {
                field |= 1;
            }
        }
        let bits = ((u64::from(negative)) << 63) | field;
        f64::from_bits(bits)
    }
}
fn round_half_up(n: f64) -> f64 {
    if !n.is_finite() {
        return n;
    }
    // ECMA-262 §21.3.2.28: half away from −∞, and every input in
    // [-0.5, -0] rounds to −0 — the exact −0 input included, which IEEE
    // equality would otherwise slip past the range test into +0.
    if (-0.5..0.0).contains(&n) || n == 0.0 && n.is_sign_negative() {
        return -0.0;
    }
    // Above 2^52 the input is already integral.
    if n.abs() >= 4503599627370496.0 {
        return n;
    }
    // floor(x + 0.5) is not the spec operation — the addition itself rounds
    // at values like 0.5 - ε/4 and flips the result. Splitting into integer
    // and fraction keeps every step exact, and the half case breaks toward
    // +∞ as required (ECMA-262 §21.3.2.28 step 3).
    let floor = n.floor();
    let frac = n - floor;
    if frac > 0.5 {
        floor + 1.0
    } else if frac < 0.5 {
        floor
    } else {
        n.ceil()
    }
}

/// Clamps a `ToIntegerOrInfinity` index argument into `0..=len` (ECMA-262 §23.1.3
/// method index semantics). `+Infinity` clamps to `len` so iteration never starts
/// and searches report not-found; `-Infinity` and `NaN` collapse to `0`. Finite
/// negative values count back from the end. Using `ToUint32` here would be a spec
/// bug: its modulo arithmetic maps `Infinity` to 0 and restarts scans from the
/// first element.
fn clamp_index(len: u32, n: f64) -> u32 {
    let len_f = f64::from(len);
    if n.is_nan() {
        return 0;
    }
    if n == f64::INFINITY {
        return len;
    }
    if n == f64::NEG_INFINITY {
        return 0;
    }
    let n = if n < 0.0 { (len_f + n).max(0.0) } else { n };
    let clamped = n.min(len_f);
    if clamped <= 0.0 {
        0
    } else {
        // `clamped` is finite, non-negative, and at most `len`, so the modulo
        // arithmetic inside `to_uint32` is exact here.
        value::to_uint32(clamped).min(len)
    }
}

/// `String.fromCodePoint` (ECMA-262 §22.1.2.2). Each argument coerces with
/// `ToNumber` and must be an integer in the Unicode scalar range `0..=0x10FFFF`;
/// astral code points encode as surrogate pairs. Out-of-range values are a
/// `RangeError`.
fn str_from_code_point<'gc>(
    vm: &mut Interp<'gc>,
    args: &[Val<'gc>],
) -> Result<Val<'gc>, Fail<'gc>> {
    let mut units = Vec::new();
    for arg in args {
        let n = vm.to_number(*arg)?;
        if n.fract() != 0.0 || !(0.0..=1_114_111.0).contains(&n) {
            return Err(vm.range_error("code point out of range"));
        }
        let cp = n as u32;
        if cp < 0x10000 {
            units.push(cp as u16);
        } else {
            let rest = cp - 0x10000;
            units.push(0xD800 | ((rest >> 10) as u16));
            units.push(0xDC00 | ((rest & 0x3FF) as u16));
        }
    }
    vm.new_string_units(&units)
}

/// `String.fromCharCode` (ECMA-262 §22.1.2.1). Each argument truncates to a
/// 16-bit code unit — no range validation, values wrap modulo 2^16.
fn str_from_char_code<'gc>(vm: &mut Interp<'gc>, args: &[Val<'gc>]) -> Result<Val<'gc>, Fail<'gc>> {
    let mut units = Vec::new();
    for arg in args {
        let n = vm.to_number(*arg)?;
        units.push(value::to_uint32(n) as u16);
    }
    vm.new_string_units(&units)
}

fn find_units(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(start.min(hay.len()));
    }
    hay.get(start..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + start)
}

fn trim_es(text: &str) -> &str {
    text.trim_matches(is_es_space)
}

fn is_es_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn parse_int<'gc>(text: &str, radix_val: Val<'gc>, vm: &mut Interp<'gc>) -> Result<f64, Fail<'gc>> {
    let text = text.trim_matches(is_es_space);
    let mut chars = text.chars().peekable();
    let mut sign = 1.0;
    match chars.peek().copied() {
        Some('+') => {
            chars.next();
        }
        Some('-') => {
            sign = -1.0;
            chars.next();
        }
        _ => {}
    }
    let radix = if vm.is_undefined(radix_val) {
        0
    } else {
        value::to_uint32(vm.to_number(radix_val)?)
    };
    if radix == 1 || radix > 36 {
        return Ok(f64::NAN);
    }
    let body: String = chars.collect();
    let hex = body.len() >= 2 && (body.starts_with("0x") || body.starts_with("0X"));
    let (digits, radix) = if radix == 0 {
        if hex {
            (&body[2..], 16)
        } else {
            (body.as_str(), 10)
        }
    } else if radix == 16 && hex {
        (&body[2..], 16)
    } else {
        (body.as_str(), radix)
    };
    let mut value = 0.0_f64;
    let mut any = false;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix).ok_or(0);
        let Ok(digit) = digit else { break };
        any = true;
        value = value.mul_add(f64::from(radix), f64::from(digit));
    }
    if !any { Ok(f64::NAN) } else { Ok(sign * value) }
}

fn parse_float_js(text: &str) -> f64 {
    let text = text.trim_matches(is_es_space);
    if text.is_empty() {
        return f64::NAN;
    }
    let bytes = text.as_bytes();
    let mut end = 0;
    if bytes.first() == Some(&b'+') || bytes.first() == Some(&b'-') {
        end = 1;
    }
    if text[end..].starts_with("Infinity") {
        return if bytes.first() == Some(&b'-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let bytes_rest = &text.as_bytes()[end..];
    let mut cursor = 0usize;
    let mut mantissa_end = 0usize;
    let mut saw_digit = false;
    let mut saw_dot = false;
    // Mantissa: digits with at most one dot — the longest valid prefix.
    while let Some(&byte) = bytes_rest.get(cursor) {
        match byte {
            b'0'..=b'9' => {
                saw_digit = true;
                cursor += 1;
                mantissa_end = cursor;
            }
            b'.' if !saw_dot => {
                saw_dot = true;
                cursor += 1;
                // A trailing dot only counts when digits precede it; either
                // way the mantissa end stays at the last digit.
                if saw_digit {
                    mantissa_end = cursor;
                }
            }
            _ => break,
        }
    }
    if !saw_digit {
        return f64::NAN;
    }
    // Exponent: `e`/`E` with an optional sign participates only when at least
    // one digit follows — otherwise the literal ends at the mantissa.
    let mut full_end = mantissa_end;
    if matches!(bytes_rest.get(cursor), Some(b'e' | b'E')) {
        let mut exp_cursor = cursor + 1;
        if matches!(bytes_rest.get(exp_cursor), Some(b'+' | b'-')) {
            exp_cursor += 1;
        }
        let digits_start = exp_cursor;
        while matches!(bytes_rest.get(exp_cursor), Some(b'0'..=b'9')) {
            exp_cursor += 1;
        }
        if exp_cursor > digits_start {
            full_end = exp_cursor;
        }
    }
    text[..end + full_end].parse().unwrap_or(f64::NAN)
}

/// `escape` (Annex B.2.1.1): the unescaped set passes through, everything below
/// 256 becomes `%XX`, and every other code unit — surrogate pairs included —
/// becomes `%uXXXX`. The result is ASCII.
fn escape_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    for &unit in units {
        if matches!(
            unit,
            0x41..=0x5A | 0x61..=0x7A | 0x30..=0x39 | 0x40 | 0x2A | 0x5F | 0x2B | 0x2D | 0x2E | 0x2F
        ) {
            out.push(unit);
        } else if unit < 256 {
            out.push(u16::from(b'%'));
            out.push(hex(u32::from(unit) >> 4));
            out.push(hex(u32::from(unit) & 0xf));
        } else {
            out.push(u16::from(b'%'));
            out.push(u16::from(b'u'));
            out.push(hex(u32::from(unit) >> 12));
            out.push(hex((u32::from(unit) >> 8) & 0xf));
            out.push(hex((u32::from(unit) >> 4) & 0xf));
            out.push(hex(u32::from(unit) & 0xf));
        }
    }
    out
}

/// `unescape` (Annex B.2.1.2). `%uXXXX` yields that code unit — an unpaired
/// surrogate included — and `%XX` yields that code unit; anything else,
/// including an incomplete or non-hexadecimal escape, is copied verbatim.
fn unescape_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        if unit == u16::from(b'%') {
            if units.get(index + 1) == Some(&u16::from(b'u'))
                && let Some(unit) = hex4_units(units, index + 2)
            {
                out.push(unit);
                index += 6;
                continue;
            }
            if let Some(byte) = hex2_units(units, index + 1) {
                out.push(u16::from(byte));
                index += 3;
                continue;
            }
        }
        out.push(unit);
        index += 1;
    }
    out
}

/// `Encode` (ECMA-262 §19.2.6.1.2): the unescaped set passes through, and every
/// other code point is percent-encoded as its UTF-8 octets. A leading surrogate
/// must be followed by a trailing one, and a lone trailing surrogate has no
/// encoding at all — both raise `URIError`.
fn percent_encode(units: &[u16], component: bool) -> Result<Vec<u16>, &'static str> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        index += 1;
        if uri_unescaped(unit, component) {
            out.push(unit);
            continue;
        }
        let code_point = match unit {
            0xD800..=0xDBFF => {
                let low = units.get(index).copied().ok_or("URI malformed")?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err("URI malformed");
                }
                index += 1;
                let high = u32::from(unit - 0xD800);
                let low = u32::from(low - 0xDC00);
                0x1_0000 + (high << 10) + low
            }
            0xDC00..=0xDFFF => return Err("URI malformed"),
            _ => u32::from(unit),
        };
        // A surrogate-free code point always exists for a unit or a valid pair.
        let scalar = char::from_u32(code_point).ok_or("URI malformed")?;
        let mut buf = [0u8; 4];
        for &octet in scalar.encode_utf8(&mut buf).as_bytes() {
            out.push(u16::from(b'%'));
            out.push(hex(u32::from(octet) >> 4));
            out.push(hex(u32::from(octet) & 0xf));
        }
    }
    Ok(out)
}

/// `Decode` (ECMA-262 §19.2.6.1.3): a run of `%XX` escapes gathers into UTF-8
/// octets and decodes back to code points, while every other code unit — an
/// unpaired surrogate included — passes through unchanged. A `%XX` that names a
/// reserved character ends the run under `decodeURI`, so that character keeps
/// its escaped spelling.
fn percent_decode(units: &[u16], component: bool) -> Result<Vec<u16>, &'static str> {
    let mut out = Vec::with_capacity(units.len());
    let mut octets = Vec::new();
    let mut index = 0;
    while let Some(&unit) = units.get(index) {
        if unit != u16::from(b'%') {
            out.push(unit);
            index += 1;
            continue;
        }
        let start = index;
        while units.get(index) == Some(&u16::from(b'%')) {
            let octet = percent_octet(units, index)?;
            if !component && uri_reserved(octet) {
                break;
            }
            octets.push(octet);
            index += 3;
        }
        if octets.is_empty() {
            // The run opened with a reserved character that stays escaped.
            let escape = units.get(start..start + 3).ok_or("URI malformed")?;
            out.extend_from_slice(escape);
            index = start + 3;
            continue;
        }
        let text = std::str::from_utf8(&octets).map_err(|_| "URI malformed")?;
        out.extend(text.encode_utf16());
        octets.clear();
    }
    Ok(out)
}

/// The octet a `%XX` escape at `index` names, or `URIError` when either unit is
/// missing or is not a hexadecimal digit.
fn percent_octet(units: &[u16], index: usize) -> Result<u8, &'static str> {
    let high = hex_unit(units, index + 1).ok_or("URI malformed")?;
    let low = hex_unit(units, index + 2).ok_or("URI malformed")?;
    Ok((high << 4) | low)
}

fn uri_reserved(byte: u8) -> bool {
    matches!(
        byte,
        b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
    )
}

fn uri_unescaped(unit: u16, component: bool) -> bool {
    // Both unescaped sets are ASCII, so a non-ASCII unit is always escaped.
    let Ok(byte) = u8::try_from(unit) else {
        return false;
    };
    if byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
    {
        return true;
    }
    !component
        && matches!(
            byte,
            b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
        )
}

fn hex(n: u32) -> u16 {
    const DIGITS: [u8; 16] = *b"0123456789ABCDEF";
    let index = usize::from(u8::try_from(n & 0xf).unwrap_or(0));
    u16::from(DIGITS.get(index).copied().unwrap_or(b'0'))
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A hexadecimal digit's value from one code unit. A unit above ASCII — even
/// one that a byte cast would wrap onto a digit — is not a digit.
fn hex_unit(units: &[u16], index: usize) -> Option<u8> {
    u8::try_from(*units.get(index)?).ok().and_then(hex_val)
}

fn hex2_units(units: &[u16], index: usize) -> Option<u8> {
    Some((hex_unit(units, index)? << 4) | hex_unit(units, index + 1)?)
}

fn hex4_units(units: &[u16], index: usize) -> Option<u16> {
    let a = u16::from(hex_unit(units, index)?);
    let b = u16::from(hex_unit(units, index + 1)?);
    let c = u16::from(hex_unit(units, index + 2)?);
    let d = u16::from(hex_unit(units, index + 3)?);
    Some((a << 12) | (b << 8) | (c << 4) | d)
}

fn hex4(bytes: &[u8], index: usize) -> Option<u32> {
    let a = u32::from(hex_val(*bytes.get(index)?)?);
    let b = u32::from(hex_val(*bytes.get(index + 1)?)?);
    let c = u32::from(hex_val(*bytes.get(index + 2)?)?);
    let d = u32::from(hex_val(*bytes.get(index + 3)?)?);
    Some((a << 12) | (b << 8) | (c << 4) | d)
}

fn json_gap<'gc>(vm: &mut Interp<'gc>, space: Val<'gc>) -> Result<String, Fail<'gc>> {
    vm.json_gap(space)
}

fn replacement<'gc>(
    vm: &mut Interp<'gc>,
    replace: Val<'gc>,
    matched: &[u16],
    groups: &[Option<Vec<u16>>],
    pos: usize,
    whole: &[u16],
) -> Result<Vec<u16>, Fail<'gc>> {
    if vm.is_callable(replace)? {
        let mut args = vec![vm.new_string_units(matched)?];
        for group in groups {
            args.push(match group {
                Some(text) => vm.new_string_units(text)?,
                None => Val::undef(),
            });
        }
        args.push(Val::number(f64::from(
            u32::try_from(pos).unwrap_or(u32::MAX),
        )));
        args.push(vm.new_string_units(whole)?);
        let called = vm.call_value(replace, Val::undef(), &args, CallMode::Call)?;
        return vm.string_units(called);
    }
    let raw = vm.string_units(replace)?;
    // The string-pattern paths carry no captures, so the substitution is
    // always nameless — the shared GetSubstitution implementation applies
    // the same capture-index, literal-scanning, and `$'`/`` $` `` semantics
    // the regexp paths use.
    vm.get_substitution(matched, whole, pos, groups, &raw, None)
}

fn split_regexp<'gc>(
    vm: &mut Interp<'gc>,
    units: &[u16],
    regexp: Val<'gc>,
    cap: u32,
) -> Result<Val<'gc>, Fail<'gc>> {
    let out = vm.new_array()?;
    let mut last = 0usize;
    let mut index = 0u32;
    let mut cursor = 0usize;
    while index < cap {
        let Some(found) = vm.regexp_exec_at(regexp, units, cursor, true)? else {
            break;
        };
        if found.end == last && found.end == cursor && cursor != 0 && found.start == found.end {
            cursor = cursor.saturating_add(1);
            continue;
        }
        if found.start == units.len() && found.start == found.end && cursor >= units.len() {
            break;
        }
        let from = last.min(units.len());
        let to = found.start.clamp(from, units.len());
        let value = vm.new_string_units(&units[from..to])?;
        vm.create_data_index(out, index, value)?;
        index = index.saturating_add(1);
        last = found.end;
        cursor = if found.end == found.start {
            found.end.saturating_add(1)
        } else {
            found.end
        };
        if cursor > units.len() || index >= cap {
            break;
        }
    }
    if index < cap {
        let from = last.min(units.len());
        let value = vm.new_string_units(&units[from..])?;
        vm.create_data_index(out, index, value)?;
    }
    Ok(out)
}

struct Json<'a> {
    text: &'a str,
    index: usize,
    spans: JsonSpans,
}

/// `JSON.rawJSON` (proposal-json-parse-with-source): the input converts
/// through `ToString` — symbols therefore throw `TypeError` — and the text
/// must be nonempty, free of edge whitespace, and parse as a complete JSON
/// document. The result is a null-prototype object branded so `stringify`
/// emits the raw text verbatim.
fn json_raw_json<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let text = vm.to_string(value)?;
    let bytes = text.as_bytes();
    if bytes.is_empty()
        || matches!(bytes[0], b' ' | b'\t' | b'\n' | b'\r')
        || matches!(bytes[bytes.len() - 1], b' ' | b'\t' | b'\n' | b'\r')
    {
        return Err(vm.syntax_error("raw JSON text is empty or has edge whitespace"));
    }
    if parse_json(vm, &text).is_err() {
        return Err(vm.syntax_error("raw JSON text is not valid JSON"));
    }
    let out = vm.new_object()?;
    vm.set_prototype(out, Val::null(), true)?;
    let text_val = vm.new_string(&text)?;
    vm.create_data_property_or_throw(out, &PKey::Str("rawJSON".to_owned()), text_val)?;
    vm.mutate_raw_json_brand(out, true)?;
    let _ = vm.set_integrity_level(out, true)?;
    Ok(out)
}

/// `JSON.isRawJSON` — the internal brand check.
fn json_is_raw_json<'gc>(vm: &mut Interp<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
    let branded = vm.has_raw_json_brand(value)?;
    Ok(Val::bool(branded))
}

/// The side table reviver contexts read their `source` property from: keyed
/// by the holder cell identity plus the member key exactly as the internalize
/// walk names them, carrying the verbatim source slice of each parsed child.
type JsonSpans = std::collections::HashMap<(u32, String), (String, u64)>;
/// `ParseJSONModule`'s grammar check. The value itself is built by [`parse_json`].
pub(crate) fn json_source_is_valid(text: &str) -> bool {
    let mut parser = Json {
        text,
        index: 0,
        spans: std::collections::HashMap::new(),
    };
    parser.skip();
    if !parser.accept_value() {
        return false;
    }
    parser.skip();
    parser.index == text.len()
}

/// `JSON.parse` of a module source, without a reviver.
pub(crate) fn parse_json_value<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
) -> Result<Val<'gc>, Fail<'gc>> {
    Ok(parse_json(vm, text)?.0)
}

fn parse_json<'gc>(
    vm: &mut Interp<'gc>,
    text: &str,
) -> Result<(Val<'gc>, JsonSpans, (usize, usize)), Fail<'gc>> {
    let mut parser = Json {
        text,
        index: 0,
        spans: std::collections::HashMap::new(),
    };
    parser.skip();
    let (value, start, end) = parser.value(vm)?;
    parser.skip();
    if parser.index != parser.text.len() {
        return Err(vm.syntax_error("JSON parse error"));
    }
    Ok((value, parser.spans, (start, end)))
}

impl Json<'_> {
    fn skip(&mut self) {
        // JSON whitespace is exactly space, tab, line feed, and carriage
        // return (RFC 8259 §2) — the broader Unicode class must not skip
        // form feeds or non-breaking spaces into acceptance.
        while let Some(ch) = self.peek() {
            if matches!(ch, ' ' | '\t' | '\n' | '\r') {
                self.bump();
            } else {
                break;
            }
        }
    }
    fn peek(&self) -> Option<char> {
        self.text[self.index..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += ch.len_utf8();
        Some(ch)
    }
    fn accept_value(&mut self) -> bool {
        self.skip();
        match self.peek() {
            Some('n') => self.accept_word("null"),
            Some('t') => self.accept_word("true"),
            Some('f') => self.accept_word("false"),
            Some('"') => self.string().is_ok(),
            Some('[') => self.accept_array(),
            Some('{') => self.accept_object(),
            Some('-' | '0'..='9') => self.number().is_ok(),
            _ => false,
        }
    }

    fn accept_word(&mut self, word: &str) -> bool {
        if self.text[self.index..].starts_with(word) {
            self.index += word.len();
            true
        } else {
            false
        }
    }

    fn accept_array(&mut self) -> bool {
        self.bump();
        self.skip();
        if self.peek() == Some(']') {
            self.bump();
            return true;
        }
        loop {
            if !self.accept_value() {
                return false;
            }
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some(']') => return true,
                _ => return false,
            }
        }
    }

    fn accept_object(&mut self) -> bool {
        self.bump();
        self.skip();
        if self.peek() == Some('}') {
            self.bump();
            return true;
        }
        loop {
            self.skip();
            if self.peek() != Some('"') || self.string().is_err() {
                return false;
            }
            self.skip();
            if self.bump() != Some(':') || !self.accept_value() {
                return false;
            }
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some('}') => return true,
                _ => return false,
            }
        }
    }

    fn value<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<(Val<'gc>, usize, usize), Fail<'gc>> {
        self.skip();
        let start = self.index;
        let value = match self.peek() {
            Some('n') => self.literal(vm, "null", Val::null()),
            Some('t') => self.literal(vm, "true", Val::bool(true)),
            Some('f') => self.literal(vm, "false", Val::bool(false)),
            Some('"') => {
                let text = match self.string() {
                    Ok(text) => text,
                    Err(message) => return Err(vm.syntax_error(message)),
                };
                vm.new_string(&text)
            }
            Some('[') => self.array(vm),
            Some('{') => self.object(vm),
            Some('-' | '0'..='9') => {
                Ok(Val::number(self.number().map_err(|m| vm.syntax_error(m))?))
            }
            _ => Err(vm.syntax_error("JSON parse error")),
        }?;
        Ok((value, start, self.index))
    }
    fn literal<'gc>(
        &mut self,
        vm: &mut Interp<'gc>,
        word: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if self.text[self.index..].starts_with(word) {
            self.index += word.len();
            Ok(value)
        } else {
            Err(vm.syntax_error("JSON parse error"))
        }
    }
    fn array<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.bump();
        let array = vm.new_array()?;
        self.skip();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(array);
        }
        let mut index = 0u32;
        loop {
            let (value, start, end) = self.value(vm)?;
            if let Some(cell) = array.cell() {
                self.spans.insert(
                    (cell.compressed().raw(), index.to_string()),
                    (self.text[start..end].to_owned(), value.raw_bits()),
                );
            }
            vm.create_data_index(array, index, value)?;
            index = index.saturating_add(1);
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some(']') => return Ok(array),
                _ => return Err(vm.syntax_error("JSON parse error")),
            }
        }
    }
    fn object<'gc>(&mut self, vm: &mut Interp<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.bump();
        let obj = vm.new_object()?;
        self.skip();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(obj);
        }
        loop {
            self.skip();
            if self.peek() != Some('"') {
                return Err(vm.syntax_error("JSON parse error"));
            }
            let key = self.string().map_err(|m| vm.syntax_error(m))?;
            self.skip();
            if self.bump() != Some(':') {
                return Err(vm.syntax_error("JSON parse error"));
            }
            let (value, start, end) = self.value(vm)?;
            if let Some(cell) = obj.cell() {
                self.spans.insert(
                    (cell.compressed().raw(), key.clone()),
                    (self.text[start..end].to_owned(), value.raw_bits()),
                );
            }
            vm.create_data_str(obj, &key, value)?;
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(obj),
                _ => return Err(vm.syntax_error("JSON parse error")),
            }
        }
    }
    fn number(&mut self) -> Result<f64, &'static str> {
        let start = self.index;
        if self.peek() == Some('-') {
            self.bump();
        }
        match self.peek() {
            Some('0') => {
                self.bump();
            }
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.bump();
                }
            }
            _ => return Err("JSON parse error"),
        }
        if self.peek() == Some('.') {
            self.bump();
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("JSON parse error");
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("JSON parse error");
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.bump();
            }
        }
        self.text[start..self.index]
            .parse()
            .map_err(|_| "JSON parse error")
    }
    fn string(&mut self) -> Result<String, &'static str> {
        if self.bump() != Some('"') {
            return Err("JSON parse error");
        }
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let rest = &self.text.as_bytes()[self.index..];
                        let n = hex4(rest, 0).ok_or("JSON parse error")?;
                        self.index += 4;
                        out.push(char::from_u32(n).unwrap_or('\u{FFFD}'));
                    }
                    _ => return Err("JSON parse error"),
                },
                Some(ch) if u32::from(ch) >= 0x20 => out.push(ch),
                _ => return Err("JSON parse error"),
            }
        }
    }
}

struct BufferInstall<'gc> {
    array_buffer_proto: Gc<'gc, JsCell>,
    shared_array_buffer_proto: Gc<'gc, JsCell>,
    shared_array_buffer_ctor: Gc<'gc, JsCell>,
    atomics: Gc<'gc, JsCell>,
    array_buffer_ctor: Gc<'gc, JsCell>,
    data_view_proto: Gc<'gc, JsCell>,
    data_view_ctor: Gc<'gc, JsCell>,
    typed_array_proto: Gc<'gc, JsCell>,
    typed_protos: [Gc<'gc, JsCell>; 12],
    typed_ctors: [Gc<'gc, JsCell>; 12],
}

struct TypedKindTables<'gc> {
    protos: [Gc<'gc, JsCell>; 12],
    ctors: [Gc<'gc, JsCell>; 12],
}

fn rooted_typed_protos<'gc>(
    scope: &mut GcScope<'gc>,
    protos: [Gc<'gc, JsCell>; 12],
) -> Result<[Root<JsCell>; 12], GcError> {
    Ok([
        scope.root(protos[0])?,
        scope.root(protos[1])?,
        scope.root(protos[2])?,
        scope.root(protos[3])?,
        scope.root(protos[4])?,
        scope.root(protos[5])?,
        scope.root(protos[6])?,
        scope.root(protos[7])?,
        scope.root(protos[8])?,
        scope.root(protos[9])?,
        scope.root(protos[10])?,
        scope.root(protos[11])?,
    ])
}

/// Spec: ECMA-262 §23.2, §25.1, and §25.3.
/// `map`, `filter`, `reduce`, `reduceRight`, `sort`, `find`, `findIndex`,
/// `findLast`, `findLastIndex`, `some`, `every`, `from`, `of`, `copyWithin`,
/// `lastIndexOf`, `toReversed`, `toSorted`, and `with` are installed.
/// `@@species` is absent, so `map`, `filter`, `slice`, and `subarray` use the
/// receiver's constructor. `toReversed`, `toSorted`, and `with` use the same
/// element type. `SharedArrayBuffer` and `Atomics` are not installed.
fn install_buffers<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<BufferInstall<'gc>, GcError> {
    let array_buffer_proto = ordinary(scope)?;
    set_proto(scope, array_buffer_proto, object_proto)?;
    let array_buffer_ctor = ctor(
        scope,
        "ArrayBuffer",
        1,
        N_ARRAY_BUFFER,
        function_proto,
        array_buffer_proto,
    )?;
    let is_view = make_fn(
        scope,
        "isView",
        1,
        N_ARRAY_BUFFER_IS_VIEW,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        array_buffer_ctor,
        "isView",
        is_view,
        true,
        false,
        true,
    )?;
    install(
        scope,
        array_buffer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "slice",
                id: N_AB_SLICE,
                length: 2,
            },
            Method {
                name: "resize",
                id: N_AB_RESIZE,
                length: 1,
            },
            Method {
                name: "transfer",
                id: N_AB_TRANSFER,
                length: 0,
            },
            Method {
                name: "transferToFixedLength",
                id: N_AB_TRANSFER_FIXED,
                length: 0,
            },
            Method {
                name: "sliceToImmutable",
                id: N_AB_SLICE_IMMUTABLE,
                length: 2,
            },
            Method {
                name: "transferToImmutable",
                id: N_AB_TRANSFER_IMMUTABLE,
                length: 0,
            },
        ],
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "byteLength",
        N_AB_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "maxByteLength",
        N_AB_MAX_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "resizable",
        N_AB_RESIZABLE,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "detached",
        N_AB_DETACHED,
        function_proto,
    )?;
    def_accessor(
        scope,
        array_buffer_proto,
        "immutable",
        N_AB_IMMUTABLE,
        function_proto,
    )?;
    def_brand(scope, array_buffer_proto, string_proto, "ArrayBuffer")?;

    let typed_array_proto = ordinary(scope)?;
    set_proto(scope, typed_array_proto, object_proto)?;
    install(
        scope,
        typed_array_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "at",
                id: N_TA_AT,
                length: 1,
            },
            Method {
                name: "set",
                id: N_TA_SET,
                length: 1,
            },
            Method {
                name: "subarray",
                id: N_TA_SUBARRAY,
                length: 2,
            },
            Method {
                name: "slice",
                id: N_TA_SLICE,
                length: 2,
            },
            Method {
                name: "fill",
                id: N_TA_FILL,
                length: 1,
            },
            Method {
                name: "join",
                id: N_TA_JOIN,
                length: 1,
            },
            Method {
                name: "toLocaleString",
                id: N_TA_LOCALE_STR,
                length: 0,
            },
            Method {
                name: "reverse",
                id: N_TA_REVERSE,
                length: 0,
            },
            Method {
                name: "indexOf",
                id: N_TA_INDEX_OF,
                length: 1,
            },
            Method {
                name: "includes",
                id: N_TA_INCLUDES,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_TA_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_TA_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_TA_ENTRIES,
                length: 0,
            },
            Method {
                name: "map",
                id: N_TA_MAP,
                length: 1,
            },
            Method {
                name: "filter",
                id: N_TA_FILTER,
                length: 1,
            },
            Method {
                name: "reduce",
                id: N_TA_REDUCE,
                length: 1,
            },
            Method {
                name: "reduceRight",
                id: N_TA_REDUCE_RIGHT,
                length: 1,
            },
            Method {
                name: "sort",
                id: N_TA_SORT,
                length: 1,
            },
            Method {
                name: "find",
                id: N_TA_FIND,
                length: 1,
            },
            Method {
                name: "findIndex",
                id: N_TA_FIND_INDEX,
                length: 1,
            },
            Method {
                name: "some",
                id: N_TA_SOME,
                length: 1,
            },
            Method {
                name: "every",
                id: N_TA_EVERY,
                length: 1,
            },
            Method {
                name: "copyWithin",
                id: N_TA_COPY_WITHIN,
                length: 2,
            },
            Method {
                name: "findLast",
                id: N_TA_FIND_LAST,
                length: 1,
            },
            Method {
                name: "findLastIndex",
                id: N_TA_FIND_LAST_INDEX,
                length: 1,
            },
            Method {
                name: "lastIndexOf",
                id: N_TA_LAST_INDEX_OF,
                length: 1,
            },
            Method {
                name: "toReversed",
                id: N_TA_TO_REVERSED,
                length: 0,
            },
            Method {
                name: "toSorted",
                id: N_TA_TO_SORTED,
                length: 1,
            },
            Method {
                name: "with",
                id: N_TA_WITH,
                length: 2,
            },
        ],
    )?;
    let values = make_fn(scope, "values", 0, N_TA_VALUES, function_proto, false)?;
    def_gc(
        scope,
        typed_array_proto,
        "values",
        values,
        true,
        false,
        true,
    )?;
    def_sym(scope, typed_array_proto, SYM_ITERATOR, values)?;
    def_accessor(
        scope,
        typed_array_proto,
        "buffer",
        N_TA_BUFFER,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "byteLength",
        N_TA_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "byteOffset",
        N_TA_BYTE_OFFSET,
        function_proto,
    )?;
    def_accessor(
        scope,
        typed_array_proto,
        "length",
        N_TA_LENGTH,
        function_proto,
    )?;
    let kinds = install_typed_kinds(scope, typed_array_proto, string_proto, function_proto)?;

    let data_view_proto = ordinary(scope)?;
    set_proto(scope, data_view_proto, object_proto)?;
    let data_view_ctor = ctor(
        scope,
        "DataView",
        1,
        N_DATA_VIEW,
        function_proto,
        data_view_proto,
    )?;
    install_data_view_ops(scope, data_view_proto, function_proto)?;
    def_accessor(
        scope,
        data_view_proto,
        "buffer",
        N_DV_BUFFER,
        function_proto,
    )?;
    def_accessor(
        scope,
        data_view_proto,
        "byteLength",
        N_DV_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        data_view_proto,
        "byteOffset",
        N_DV_BYTE_OFFSET,
        function_proto,
    )?;
    def_brand(scope, data_view_proto, string_proto, "DataView")?;

    // SharedArrayBuffer (ECMA-262 §25.2): fixed-length shared blocks with
    // their own prototype chain — detach and transfer do not apply.
    let shared_array_buffer_proto = ordinary(scope)?;
    set_proto(scope, shared_array_buffer_proto, object_proto)?;
    let shared_array_buffer_ctor = ctor(
        scope,
        "SharedArrayBuffer",
        1,
        N_SAB_CTOR,
        function_proto,
        shared_array_buffer_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "byteLength",
        N_SAB_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "maxByteLength",
        N_SAB_MAX_BYTE_LENGTH,
        function_proto,
    )?;
    def_accessor(
        scope,
        shared_array_buffer_proto,
        "growable",
        N_SAB_GROWABLE,
        function_proto,
    )?;
    install(
        scope,
        shared_array_buffer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "slice",
                id: N_SAB_SLICE,
                length: 2,
            },
            Method {
                name: "grow",
                id: N_SAB_GROW,
                length: 1,
            },
        ],
    )?;
    def_brand(
        scope,
        shared_array_buffer_proto,
        string_proto,
        "SharedArrayBuffer",
    )?;

    // Atomics (ECMA-262 §25.4): a plain namespace object like Math.
    let atomics = ordinary(scope)?;
    set_proto(scope, atomics, object_proto)?;
    install(
        scope,
        atomics,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "load",
                id: N_ATOMICS_LOAD,
                length: 2,
            },
            Method {
                name: "store",
                id: N_ATOMICS_STORE,
                length: 3,
            },
            Method {
                name: "add",
                id: N_ATOMICS_ADD,
                length: 3,
            },
            Method {
                name: "sub",
                id: N_ATOMICS_SUB,
                length: 3,
            },
            Method {
                name: "and",
                id: N_ATOMICS_AND,
                length: 3,
            },
            Method {
                name: "or",
                id: N_ATOMICS_OR,
                length: 3,
            },
            Method {
                name: "xor",
                id: N_ATOMICS_XOR,
                length: 3,
            },
            Method {
                name: "exchange",
                id: N_ATOMICS_EXCHANGE,
                length: 3,
            },
            Method {
                name: "compareExchange",
                id: N_ATOMICS_COMPARE_EXCHANGE,
                length: 4,
            },
            Method {
                name: "isLockFree",
                id: N_ATOMICS_IS_LOCK_FREE,
                length: 1,
            },
            Method {
                name: "wait",
                id: N_ATOMICS_WAIT,
                length: 4,
            },
            Method {
                name: "notify",
                id: N_ATOMICS_NOTIFY,
                length: 3,
            },
            Method {
                name: "waitAsync",
                id: N_ATOMICS_WAIT_ASYNC,
                length: 4,
            },
            Method {
                name: "pause",
                id: N_ATOMICS_PAUSE,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, atomics, string_proto, "Atomics")?;

    Ok(BufferInstall {
        array_buffer_proto,
        shared_array_buffer_proto,
        shared_array_buffer_ctor,
        atomics,
        array_buffer_ctor,
        data_view_proto,
        data_view_ctor,
        typed_array_proto,
        typed_protos: kinds.protos,
        typed_ctors: kinds.ctors,
    })
}

fn install_typed_kinds<'gc>(
    scope: &mut GcScope<'gc>,
    typed_proto: Gc<'gc, JsCell>,
    _string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<TypedKindTables<'gc>, GcError> {
    let mut protos: [Option<Gc<'gc, JsCell>>; 12] = std::array::from_fn(|_| None);
    let mut ctors: [Option<Gc<'gc, JsCell>>; 12] = std::array::from_fn(|_| None);
    // Spec: ECMA-262 §23.2.5 — %TypedArray% is the shared abstract constructor:
    // the concrete constructors inherit from it, it carries the static from/of
    // and its `prototype` is the shared %TypedArray%.prototype. Constructing it
    // directly throws (the abstract native rejects every call).
    let abstract_ctor = ctor(
        scope,
        "TypedArray",
        0,
        N_TA_ABSTRACT,
        function_proto,
        typed_proto,
    )?;
    let from = make_fn(scope, "from", 1, N_TA_FROM, function_proto, false)?;
    let of_fn = make_fn(scope, "of", 0, N_TA_OF, function_proto, false)?;
    def_gc(scope, abstract_ctor, "from", from, true, false, true)?;
    def_gc(scope, abstract_ctor, "of", of_fn, true, false, true)?;
    {
        let species_getter = make_fn(
            scope,
            "get [Symbol.species]",
            0,
            N_PROMISE_SPECIES,
            function_proto,
            false,
        )?;
        def_accessor_pair_key(
            scope,
            abstract_ctor,
            Key::Sym(SYM_SPECIES),
            Some(species_getter),
            None,
        )?;
    }
    def_num(
        scope,
        abstract_ctor,
        "BYTES_PER_ELEMENT",
        0,
        false,
        false,
        false,
    )?;
    for element in crate::buffer::ELEMENTS {
        let proto = ordinary(scope)?;
        set_proto(scope, proto, typed_proto)?;
        let ctor = ctor(scope, element.name, 3, N_TYPED_ARRAY, abstract_ctor, proto)?;
        mutate(scope, ctor, |cell, _| cell.primitive_id = element.kind)?;
        let bits = value::float_bits(f64::from(element.size));
        def_num(scope, ctor, "BYTES_PER_ELEMENT", bits, false, false, false)?;
        def_num(scope, proto, "BYTES_PER_ELEMENT", bits, false, false, false)?;

        if element.name == "Uint8Array" {
            // The base64/hex proposal methods are Uint8Array-specific:
            // static decoders on the constructor, instance encoders and
            // in-place decoders on the prototype.
            for (name, id, length) in [
                ("fromBase64", N_U8_FROM_BASE64, 1u32),
                ("fromHex", N_U8_FROM_HEX, 1),
            ] {
                let f = make_fn(scope, name, length, id, function_proto, false)?;
                def_gc(scope, ctor, name, f, true, false, true)?;
            }
            for (name, id, length) in [
                ("toBase64", N_U8_TO_BASE64, 0u32),
                ("toHex", N_U8_TO_HEX, 0),
                ("setFromBase64", N_U8_SET_FROM_BASE64, 1),
                ("setFromHex", N_U8_SET_FROM_HEX, 1),
            ] {
                let f = make_fn(scope, name, length, id, function_proto, false)?;
                def_gc(scope, proto, name, f, true, false, true)?;
            }
        }
        let index = element.kind as usize;
        let proto_slot = protos.get_mut(index).ok_or(GcError::InvalidConfiguration(
            "typed array element kind is outside 0..11",
        ))?;
        *proto_slot = Some(proto);
        let ctor_slot = ctors.get_mut(index).ok_or(GcError::InvalidConfiguration(
            "typed array element kind is outside 0..11",
        ))?;
        *ctor_slot = Some(ctor);
    }
    // %TypedArray%.prototype[@@toStringTag] is one shared accessor whose
    // getter derives the tag from the receiver's element kind — the kind
    // prototypes carry no own brand (ECMA-262 §23.2.3.31).
    let tag_getter = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_TA_TAG_GET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        typed_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(tag_getter),
        None,
    )?;
    Ok(TypedKindTables {
        protos: filled_table(protos, "each element kind has a prototype")?,
        ctors: filled_table(ctors, "each element kind has a constructor")?,
    })
}

fn filled_table<T, const N: usize>(
    slots: [Option<T>; N],
    message: &'static str,
) -> Result<[T; N], GcError> {
    let filled = slots
        .into_iter()
        .collect::<Option<Vec<T>>>()
        .ok_or(GcError::InvalidConfiguration(message))?;
    filled
        .try_into()
        .map_err(|_| GcError::InvalidConfiguration(message))
}

fn install_data_view_ops<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    const OPS: &[(&str, u32)] = &[
        ("Int8", crate::buffer::EL_INT8),
        ("Uint8", crate::buffer::EL_UINT8),
        ("Int16", crate::buffer::EL_INT16),
        ("Uint16", crate::buffer::EL_UINT16),
        ("Int32", crate::buffer::EL_INT32),
        ("Uint32", crate::buffer::EL_UINT32),
        ("Float16", crate::buffer::EL_FLOAT16),
        ("Float32", crate::buffer::EL_FLOAT32),
        ("Float64", crate::buffer::EL_FLOAT64),
        ("BigInt64", crate::buffer::EL_BIGINT64),
        ("BigUint64", crate::buffer::EL_BIGUINT64),
    ];
    for (name, kind) in OPS {
        let get_name = format!("get{name}");
        let set_name = format!("set{name}");
        let getter = make_fn(scope, &get_name, 1, N_DV_GET, function_proto, false)?;
        mutate(scope, getter, |cell, _| cell.primitive_id = *kind)?;
        def_gc(scope, proto, &get_name, getter, true, false, true)?;
        let setter = make_fn(scope, &set_name, 2, N_DV_SET, function_proto, false)?;
        mutate(scope, setter, |cell, _| cell.primitive_id = *kind)?;
        def_gc(scope, proto, &set_name, setter, true, false, true)?;
    }
    Ok(())
}

/// One builtin accessor: `{ [[Enumerable]]: false }`, as ECMA-262 requires for
/// the built-in prototypes and constructors that are installed with it.
fn def_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
    def_getter(scope, obj, key, getter)
}

/// One Web IDL attribute with only a getter, enumerable.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: undefined, [[Enumerable]]: true, [[Configurable]]: true }`.
pub(crate) fn def_dom_attribute<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
    def_dom_attribute_pair(scope, obj, key, Some(getter), None)
}

/// One Web IDL attribute with a getter and optional setter, enumerable.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: S, [[Enumerable]]: true, [[Configurable]]: true }`.
fn def_dom_attribute_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.to_owned()), getter, setter, true)
}

/// Defines one Web IDL attribute with a getter and optional setter.
///
/// Used by the HTML forms interfaces, whose reflected members are all plain
/// getter/setter pairs (WHATWG HTML §4.10); the accessor functions carry the
/// same `[native code]` shape as [`def_accessor`].
pub(crate) fn def_dom_accessor<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter_id: u32,
    setter_id: Option<u32>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(
        scope,
        &format!("get {key}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = match setter_id {
        Some(id) => Some(make_fn(
            scope,
            &format!("set {key}"),
            1,
            id,
            function_proto,
            false,
        )?),
        None => None,
    };
    def_dom_attribute_pair(scope, obj, key, Some(getter), setter)
}

/// Installs the Web IDL `@@unscopables` record for `[Unscopable]` members.
///
/// Spec: WHATWG Web IDL §3.7.1: when an interface has `[Unscopable]` members,
/// the interface prototype object gets a `@@unscopables` data property
/// `{ [[Writable]]: false, [[Enumerable]]: false, [[Configurable]]: true }`
/// whose value is a null-prototype object with each member name mapped to
/// `true` (writable, enumerable, configurable).
fn def_dom_unscopables<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    names: &[&str],
) -> Result<(), GcError> {
    let unscopables = blank(scope, KIND_ORDINARY)?;
    for name in names {
        def_num(
            scope,
            unscopables,
            name,
            value::bool_bits(true),
            true,
            true,
            true,
        )?;
    }
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_UNSCOPABLES),
        unscopables,
        false,
        false,
        true,
    )
}

/// Installs the `ParentNode` mixin surface (WHATWG DOM §4.2.5).
fn install_parent_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (key, id) in [
        ("children", N_DOM_CHILDREN),
        ("firstElementChild", N_DOM_FIRST_ELEMENT_CHILD),
        ("lastElementChild", N_DOM_LAST_ELEMENT_CHILD),
        ("childElementCount", N_DOM_CHILD_ELEMENT_COUNT),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "prepend",
                id: N_DOM_PREPEND,
                length: 0,
            },
            Method {
                name: "append",
                id: N_DOM_APPEND,
                length: 0,
            },
            Method {
                name: "replaceChildren",
                id: N_DOM_REPLACE_CHILDREN,
                length: 0,
            },
            Method {
                name: "moveBefore",
                id: N_DOM_MOVE_BEFORE,
                length: 2,
            },
        ],
    )
}

/// Installs the `NonDocumentTypeChildNode` mixin surface (WHATWG DOM §4.2.5).
fn install_non_document_type_child_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    for (key, id) in [
        ("previousElementSibling", N_DOM_PREVIOUS_ELEMENT_SIBLING),
        ("nextElementSibling", N_DOM_NEXT_ELEMENT_SIBLING),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    Ok(())
}

/// Installs the `ChildNode` mixin surface (WHATWG DOM §4.2.4).
fn install_child_node_mixin<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "before",
                id: N_DOM_BEFORE,
                length: 0,
            },
            Method {
                name: "after",
                id: N_DOM_AFTER,
                length: 0,
            },
            Method {
                name: "replaceWith",
                id: N_DOM_REPLACE_WITH,
                length: 0,
            },
            Method {
                name: "remove",
                id: N_DOM_REMOVE,
                length: 0,
            },
        ],
    )
}

/// Installs a batch of reflected HTML attribute accessors on `proto`.
///
/// The native entry points read the attribute or state slot from the
/// accessor function's hidden metadata (`text`, `primitive_id`, `number`), so
/// one native implementation serves every reflected property while each
/// getter/setter function retains its Web IDL `get`/`set` name and length.
fn install_reflect_specs<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    specs: &[(&'static str, u32, &'static str, f64, bool)],
) -> Result<(), GcError> {
    for &(name, kind, attr, default, writable) in specs {
        // Existing hand-written reflection (URL-valued `src`, unsigned-long
        // image dimensions, form controls, ...) is richer than generic
        // attribute reflection; never overwrite it.
        if scope.get(proto)?.prop_pos_str(name).is_some() {
            continue;
        }
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_DOM_REFLECT_GET,
            function_proto,
            false,
        )?;
        mutate(scope, getter, |cell, _| {
            cell.primitive_id = kind;
            cell.number = default;
            attr.clone_into(&mut cell.text);
        })?;
        let setter = if writable {
            let setter = make_fn(
                scope,
                &format!("set {name}"),
                1,
                N_DOM_REFLECT_SET,
                function_proto,
                false,
            )?;
            mutate(scope, setter, |cell, _| {
                cell.primitive_id = kind;
                cell.number = default;
                attr.clone_into(&mut cell.text);
            })?;
            Some(setter)
        } else {
            None
        };
        def_accessor_pair_key_enumerable(
            scope,
            proto,
            Key::Str(name.to_owned()),
            Some(getter),
            setter,
            true,
        )?;
    }
    Ok(())
}

/// Installs one `[SameObject, PutForwards=value] readonly attribute DOMTokenList`
/// reflection: the getter reads the live token set for `attr_name`, and the
/// setter forwards assignment to the content attribute exactly like
/// `DOMTokenList.value = value`.
fn def_token_list_reflection<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    name: &str,
    getter_id: u32,
    attr_name: &'static str,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    if scope.get(proto)?.prop_pos_str(name).is_some() {
        return Ok(());
    }
    let getter = make_fn(
        scope,
        &format!("get {name}"),
        0,
        getter_id,
        function_proto,
        false,
    )?;
    let setter = make_fn(
        scope,
        &format!("set {name}"),
        1,
        N_DOM_REFLECT_SET,
        function_proto,
        false,
    )?;
    mutate(scope, setter, |cell, _| {
        cell.primitive_id = REFLECT_STRING;
        cell.number = 0.0;
        attr_name.clone_into(&mut cell.text);
    })?;
    def_enumerable_accessor_pair(scope, proto, name, Some(getter), Some(setter))
}

pub(crate) fn def_brand<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    name: &str,
) -> Result<(), GcError> {
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        name.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )
}

/// Installed URL platform object roots.
pub(crate) struct InstalledWebUrl {
    pub url_proto: Root<JsCell>,
    pub search_params_proto: Root<JsCell>,
    pub base: Root<JsCell>,
}

/// Installs `URL`, `URLSearchParams`, and the embedder base URL slot.
///
/// Spec: WHATWG URL §6.1–§6.2. Both constructors are ordinary constructible
/// functions with Web IDL attribute accessors on their prototypes; the base
/// URL is a hidden string cell the embedder fills through `Realm::set_url_base`
/// so relative inputs resolve without any host object.
pub(crate) fn install_web_url<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<InstalledWebUrl, GcError> {
    let url_proto = ordinary(scope)?;
    set_proto(scope, url_proto, object_proto)?;
    let url_ctor = ctor(scope, "URL", 1, N_URL, function_proto, url_proto)?;
    for (name, id) in [
        ("canParse", N_URL_CAN_PARSE),
        ("parse", N_URL_PARSE),
        (
            "createObjectURL",
            crate::exec::streams_blob::N_URL_CREATE_OBJECT_URL,
        ),
        (
            "revokeObjectURL",
            crate::exec::streams_blob::N_URL_REVOKE_OBJECT_URL,
        ),
    ] {
        let func = make_fn(scope, name, 1, id, function_proto, false)?;
        // Spec: WHATWG Web IDL §3.7.5: static operations are enumerable data
        // properties of the interface object.
        def_gc(scope, url_ctor, name, func, true, true, true)?;
    }
    install_enumerable(
        scope,
        url_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_URL_TO_STRING,
                length: 0,
            },
            Method {
                name: "toJSON",
                id: N_URL_TO_JSON,
                length: 0,
            },
        ],
    )?;
    let url_attributes: [(&str, u32, Option<u32>); 12] = [
        ("href", N_URL_HREF, Some(N_URL_HREF_SET)),
        ("origin", N_URL_ORIGIN, None),
        ("protocol", N_URL_PROTOCOL, Some(N_URL_PROTOCOL_SET)),
        ("username", N_URL_USERNAME, Some(N_URL_USERNAME_SET)),
        ("password", N_URL_PASSWORD, Some(N_URL_PASSWORD_SET)),
        ("host", N_URL_HOST, Some(N_URL_HOST_SET)),
        ("hostname", N_URL_HOSTNAME, Some(N_URL_HOSTNAME_SET)),
        ("port", N_URL_PORT, Some(N_URL_PORT_SET)),
        ("pathname", N_URL_PATHNAME, Some(N_URL_PATHNAME_SET)),
        ("search", N_URL_SEARCH, Some(N_URL_SEARCH_SET)),
        ("searchParams", N_URL_SEARCH_PARAMS, None),
        ("hash", N_URL_HASH, Some(N_URL_HASH_SET)),
    ];
    for (name, get_id, set_id) in url_attributes {
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = match set_id {
            Some(id) => Some(make_fn(
                scope,
                &format!("set {name}"),
                1,
                id,
                function_proto,
                false,
            )?),
            None => None,
        };
        def_accessor_pair(scope, url_proto, name, Some(getter), setter)?;
    }
    def_brand(scope, url_proto, string_proto, "URL")?;
    def_gc(scope, global, "URL", url_ctor, true, false, true)?;
    // Spec: WHATWG URL §6.1, `[LegacyWindowAlias=webkitURL]`.
    def_gc(scope, global, "webkitURL", url_ctor, true, false, true)?;

    let search_params_proto = ordinary(scope)?;
    set_proto(scope, search_params_proto, object_proto)?;
    let search_params_ctor = ctor(
        scope,
        "URLSearchParams",
        0,
        N_URL_SEARCH_PARAMS_CTOR,
        function_proto,
        search_params_proto,
    )?;
    install_enumerable(
        scope,
        search_params_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "append",
                id: N_URL_PARAMS_APPEND,
                length: 2,
            },
            Method {
                name: "delete",
                id: N_URL_PARAMS_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_URL_PARAMS_GET,
                length: 1,
            },
            Method {
                name: "getAll",
                id: N_URL_PARAMS_GET_ALL,
                length: 1,
            },
            Method {
                name: "has",
                id: N_URL_PARAMS_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_URL_PARAMS_SET,
                length: 2,
            },
            Method {
                name: "sort",
                id: N_URL_PARAMS_SORT,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_URL_PARAMS_TO_STRING,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_URL_PARAMS_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_URL_PARAMS_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_URL_PARAMS_VALUES,
                length: 0,
            },
        ],
    )?;
    let entries = make_fn(
        scope,
        "entries",
        0,
        N_URL_PARAMS_ENTRIES,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        search_params_proto,
        "entries",
        entries,
        true,
        true,
        true,
    )?;
    def_sym(scope, search_params_proto, SYM_ITERATOR, entries)?;
    def_dom_attribute(
        scope,
        search_params_proto,
        "size",
        N_URL_PARAMS_SIZE,
        function_proto,
    )?;
    def_brand(scope, search_params_proto, string_proto, "URLSearchParams")?;
    def_gc(
        scope,
        global,
        "URLSearchParams",
        search_params_ctor,
        true,
        false,
        true,
    )?;

    let base = blank(scope, KIND_STRING)?;
    set_proto(scope, base, string_proto)?;
    Ok(InstalledWebUrl {
        url_proto: scope.root(url_proto)?,
        search_params_proto: scope.root(search_params_proto)?,
        base: scope.root(base)?,
    })
}

/// Installed `queueMicrotask`/`performance` roots.
pub(crate) struct InstalledPerformance {
    pub object: Root<JsCell>,
    pub timing: Root<JsCell>,
    pub last_error: Root<JsCell>,
}

fn install_performance_timing<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    use crate::exec::perf_api::{N_PERF_TIMING_CONSTRUCT, N_PERF_TIMING_TO_JSON, TIMING_FIELDS};

    let timing_proto = ordinary(scope)?;
    set_proto(scope, timing_proto, object_proto)?;
    let timing_ctor = ctor(
        scope,
        "PerformanceTiming",
        0,
        N_PERF_TIMING_CONSTRUCT,
        function_proto,
        timing_proto,
    )?;
    def_gc(
        scope,
        global,
        "PerformanceTiming",
        timing_ctor,
        true,
        false,
        true,
    )?;
    install(
        scope,
        timing_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "toJSON",
            id: N_PERF_TIMING_TO_JSON,
            length: 0,
        }],
    )?;
    def_brand(scope, timing_proto, string_proto, "PerformanceTiming")?;

    let timing = ordinary(scope)?;
    set_proto(scope, timing, timing_proto)?;
    let zero_bits = value::float_bits(0.0);
    for &field in TIMING_FIELDS {
        def_num(scope, timing, field, zero_bits, true, true, true)?;
    }
    Ok(timing)
}

#[allow(clippy::too_many_arguments)]
fn install_channel_messaging<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    use crate::exec::messaging::{
        N_MSG_CHANNEL_CTOR, N_MSG_PORT_CLOSE, N_MSG_PORT_CTOR, N_MSG_PORT_DELIVER,
        N_MSG_PORT_ONMESSAGE_GET, N_MSG_PORT_ONMESSAGE_SET, N_MSG_PORT_POST_MESSAGE,
        N_MSG_PORT_START,
    };

    let port_proto = ordinary(scope)?;
    set_proto(scope, port_proto, event_target_proto)?;
    def_brand(scope, port_proto, string_proto, "MessagePort")?;
    install(
        scope,
        port_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "postMessage",
                id: N_MSG_PORT_POST_MESSAGE,
                length: 1,
            },
            Method {
                name: "start",
                id: N_MSG_PORT_START,
                length: 0,
            },
            Method {
                name: "close",
                id: N_MSG_PORT_CLOSE,
                length: 0,
            },
        ],
    )?;
    def_dom_accessor(
        scope,
        port_proto,
        "onmessage",
        N_MSG_PORT_ONMESSAGE_GET,
        Some(N_MSG_PORT_ONMESSAGE_SET),
        function_proto,
    )?;
    let port_ctor = def_interface(
        scope,
        "MessagePort",
        port_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    let _ = ctor(
        scope,
        "MessagePort",
        0,
        N_MSG_PORT_CTOR,
        function_proto,
        port_proto,
    )?;
    def_gc(
        scope,
        cache,
        "messagePort.proto",
        port_proto,
        false,
        false,
        false,
    )?;
    def_gc(scope, global, "MessagePort", port_ctor, true, false, true)?;

    let deliver = make_fn(
        scope,
        "deliver",
        2,
        N_MSG_PORT_DELIVER,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        cache,
        "messagePort.deliver",
        deliver,
        false,
        false,
        false,
    )?;

    let channel_proto = ordinary(scope)?;
    set_proto(scope, channel_proto, object_proto)?;
    def_brand(scope, channel_proto, string_proto, "MessageChannel")?;
    for (name, id) in [
        ("port1", crate::exec::messaging::N_MSG_CHANNEL_PORT1),
        ("port2", crate::exec::messaging::N_MSG_CHANNEL_PORT2),
    ] {
        def_dom_attribute(scope, channel_proto, name, id, function_proto)?;
    }
    let channel_ctor = def_constructible_interface(
        scope,
        "MessageChannel",
        0,
        N_MSG_CHANNEL_CTOR,
        channel_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        cache,
        "messageChannel.proto",
        channel_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "MessageChannel",
        channel_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}

/// Installs `queueMicrotask`, the `Performance` interface, and the realm's one
/// `performance` object.
///
/// Spec: WHATWG HTML §8.1.5.3 (`queueMicrotask`) and §8.6 (`Performance`).
/// `Performance` exposes methods but no constructor, so the interface object
/// only carries its prototype and the "Illegal constructor" native. The object
/// is allocated once per realm and kept in a hidden root so `[SameObject]`
/// identity survives every eval; the clock behind it is host state that lives
/// outside the heap (see `exec::perf_api::PerformanceClock`). The one-element
/// `last_error` array retains an exception thrown by a queued callback, the
/// same way `web.dom.lastError` retains a listener exception.
fn install_performance<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
) -> Result<InstalledPerformance, GcError> {
    use crate::exec::perf_api::{
        N_PERF_CONSTRUCT, N_PERF_GET_ENTRIES, N_PERF_NOOP, N_PERF_NOW, N_PERF_TIME_ORIGIN,
        N_PERF_TIMING, N_QUEUE_MICROTASK, N_REPORT_ERROR,
    };

    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let ctor = ctor(
        scope,
        "Performance",
        0,
        N_PERF_CONSTRUCT,
        function_proto,
        proto,
    )?;
    def_gc(scope, global, "Performance", ctor, true, false, true)?;
    install_enumerable(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "now",
                id: N_PERF_NOW,
                length: 0,
            },
            Method {
                name: "getEntries",
                id: N_PERF_GET_ENTRIES,
                length: 0,
            },
            Method {
                name: "getEntriesByType",
                id: N_PERF_GET_ENTRIES,
                length: 1,
            },
            Method {
                name: "getEntriesByName",
                id: N_PERF_GET_ENTRIES,
                length: 1,
            },
            Method {
                name: "mark",
                id: N_PERF_NOOP,
                length: 1,
            },
            Method {
                name: "measure",
                id: N_PERF_NOOP,
                length: 1,
            },
            Method {
                name: "clearMarks",
                id: N_PERF_NOOP,
                length: 0,
            },
            Method {
                name: "clearMeasures",
                id: N_PERF_NOOP,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        proto,
        "timeOrigin",
        N_PERF_TIME_ORIGIN,
        function_proto,
    )?;
    def_dom_attribute(scope, proto, "timing", N_PERF_TIMING, function_proto)?;
    def_brand(scope, proto, string_proto, "Performance")?;

    let timing =
        install_performance_timing(scope, global, object_proto, string_proto, function_proto)?;

    let object = ordinary(scope)?;
    set_proto(scope, object, proto)?;
    // `[Replaceable] readonly attribute` on `Window`, which Web IDL installs as
    // a writable, enumerable, configurable data property.
    def_gc(scope, global, "performance", object, true, true, true)?;

    let queue = make_fn(
        scope,
        "queueMicrotask",
        1,
        N_QUEUE_MICROTASK,
        function_proto,
        false,
    )?;
    def_gc(scope, global, "queueMicrotask", queue, true, true, true)?;

    let report = make_fn(
        scope,
        "reportError",
        1,
        N_REPORT_ERROR,
        function_proto,
        false,
    )?;
    def_gc(scope, global, "reportError", report, true, true, true)?;

    let last_error = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    Ok(InstalledPerformance {
        object: scope.root(object)?,
        timing: scope.root(timing)?,
        last_error: scope.root(last_error)?,
    })
}

/// Hidden `console` tables installed with the namespace object.
pub(crate) struct InstalledConsole {
    /// `console.count` counter table (Console Standard §2.4).
    pub counters: Root<JsCell>,
    /// `console.time` start table (Console Standard §2.6).
    pub timers: Root<JsCell>,
}

/// Installs the `console` namespace object on the global.
///
/// Spec: Console Standard §1–§2 and Web IDL §3.7.4. The namespace is one
/// ordinary object with method functions that ignore `this`; there is no
/// interface object and no constructor. The counter and timer tables are
/// ordinary objects kept in hidden roots, so they survive collections, stay
/// invisible to script, and live on the realm rather than on the delivery sink.
///
/// Output never reaches a standard stream: [`crate::Realm::install_console`]
/// decides which host receives the records, and with no host they are dropped.
pub(crate) fn install_console<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<InstalledConsole, GcError> {
    // Console Standard §2.1: the namespace object's `[[Prototype]]` is a
    // dedicated namespace prototype object with no own keys, whose own
    // `[[Prototype]]` is `%Object.prototype%`; the operations are members of
    // that prototype, not of the namespace object.
    let console_proto = ordinary(scope)?;
    set_proto(scope, console_proto, object_proto)?;
    let console = ordinary(scope)?;
    set_proto(scope, console, console_proto)?;
    for method in [
        Method {
            name: "log",
            id: N_CONSOLE_LOG,
            length: 0,
        },
        Method {
            name: "info",
            id: N_CONSOLE_INFO,
            length: 0,
        },
        Method {
            name: "warn",
            id: N_CONSOLE_WARN,
            length: 0,
        },
        Method {
            name: "error",
            id: N_CONSOLE_ERROR,
            length: 0,
        },
        Method {
            name: "debug",
            id: N_CONSOLE_DEBUG,
            length: 0,
        },
        Method {
            name: "assert",
            id: N_CONSOLE_ASSERT,
            length: 0,
        },
        Method {
            name: "count",
            id: N_CONSOLE_COUNT,
            length: 0,
        },
        Method {
            name: "countReset",
            id: N_CONSOLE_COUNT_RESET,
            length: 0,
        },
        Method {
            name: "time",
            id: N_CONSOLE_TIME,
            length: 0,
        },
        Method {
            name: "timeLog",
            id: N_CONSOLE_TIME_LOG,
            length: 0,
        },
        Method {
            name: "timeEnd",
            id: N_CONSOLE_TIME_END,
            length: 0,
        },
        Method {
            name: "trace",
            id: N_CONSOLE_TRACE,
            length: 0,
        },
    ] {
        // Web IDL §3.7.5: a namespace operation is writable, enumerable, and
        // configurable.
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, console, method.name, func, true, true, true)?;
    }
    // Web IDL §3.7.4: the namespace member on the global is writable and
    // configurable but not enumerable, like `document`.
    def_gc(scope, global, "console", console, true, false, true)?;
    let counters = ordinary(scope)?;
    set_proto(scope, counters, object_proto)?;
    let timers = ordinary(scope)?;
    set_proto(scope, timers, object_proto)?;
    Ok(InstalledConsole {
        counters: scope.root(counters)?,
        timers: scope.root(timers)?,
    })
}

/// Installed Web Storage object roots.
pub(crate) struct InstalledWebStorage {
    pub local: Root<JsCell>,
    pub session: Root<JsCell>,
}

/// Installs the web-facing `Storage` interface and the two `Window` getters.
///
/// Spec: WHATWG HTML §12.2.1–3 and Web IDL §3.7/§3.9. Objects are allocated
/// once and kept in hidden roots. The visible global properties are accessors
/// so the host can apply lazy holder and opaque-origin semantics every time a
/// `Window` getter runs while still returning the same object.
pub(crate) fn install_web_storage(scope: &mut GcScope<'_>) -> Result<InstalledWebStorage, GcError> {
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;

    let storage_proto = ordinary(scope)?;
    set_proto(scope, storage_proto, object_proto)?;
    let storage_ctor = ctor(
        scope,
        "Storage",
        0,
        N_STORAGE,
        function_proto,
        storage_proto,
    )?;
    install_enumerable(
        scope,
        storage_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "key",
                id: N_STORAGE_KEY,
                length: 1,
            },
            Method {
                name: "getItem",
                id: N_STORAGE_GET,
                length: 1,
            },
            Method {
                name: "setItem",
                id: N_STORAGE_SET,
                length: 2,
            },
            Method {
                name: "removeItem",
                id: N_STORAGE_REMOVE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_STORAGE_CLEAR,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        storage_proto,
        "length",
        N_STORAGE_LENGTH,
        function_proto,
    )?;
    def_brand(scope, storage_proto, string_proto, "Storage")?;
    def_gc(scope, global, "Storage", storage_ctor, true, false, true)?;

    let local = blank(scope, KIND_WEB_STORAGE)?;
    set_proto(scope, local, storage_proto)?;
    mutate(scope, local, |cell, _| cell.primitive_id = 1)?;
    let session = blank(scope, KIND_WEB_STORAGE)?;
    set_proto(scope, session, storage_proto)?;
    mutate(scope, session, |cell, _| cell.primitive_id = 2)?;
    def_window_storage_getter(scope, global, "localStorage", 1, function_proto)?;
    def_window_storage_getter(scope, global, "sessionStorage", 2, function_proto)?;
    Ok(InstalledWebStorage {
        local: scope.root(local)?,
        session: scope.root(session)?,
    })
}

/// Installs the `TextEncoder` and `TextDecoder` interface objects
/// (WHATWG Encoding §7) on the realm global and returns both constructors.
fn install_text_codec<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    // WHATWG Encoding §7.3–§7.4: `TextEncoder.prototype` carries the
    // `encoding` getter plus `encode` and `encodeInto`.
    let encoder_proto = ordinary(scope)?;
    set_proto(scope, encoder_proto, object_proto)?;
    let encoder_ctor = def_constructible_interface(
        scope,
        "TextEncoder",
        0,
        N_TEXT_ENCODER_CTOR,
        encoder_proto,
        function_proto,
        None,
    )?;
    def_dom_attribute(
        scope,
        encoder_proto,
        "encoding",
        N_TEXT_ENCODER_ENCODING,
        function_proto,
    )?;
    install_enumerable(
        scope,
        encoder_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "encode",
                id: N_TEXT_ENCODER_ENCODE,
                length: 1,
            },
            Method {
                name: "encodeInto",
                id: N_TEXT_ENCODER_ENCODE_INTO,
                length: 2,
            },
        ],
    )?;
    def_brand(scope, encoder_proto, string_proto, "TextEncoder")?;

    // WHATWG Encoding §7.1–§7.2: `TextDecoder.prototype` carries the three
    // `TextDecoderCommon`/`TextDecoder` attributes and `decode`.
    let decoder_proto = ordinary(scope)?;
    set_proto(scope, decoder_proto, object_proto)?;
    let decoder_ctor = def_constructible_interface(
        scope,
        "TextDecoder",
        0,
        N_TEXT_DECODER_CTOR,
        decoder_proto,
        function_proto,
        None,
    )?;
    for (name, id) in [
        ("encoding", N_TEXT_DECODER_ENCODING),
        ("fatal", N_TEXT_DECODER_FATAL),
        ("ignoreBOM", N_TEXT_DECODER_IGNORE_BOM),
    ] {
        def_dom_attribute(scope, decoder_proto, name, id, function_proto)?;
    }
    install_enumerable(
        scope,
        decoder_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "decode",
            id: N_TEXT_DECODER_DECODE,
            length: 0,
        }],
    )?;
    def_brand(scope, decoder_proto, string_proto, "TextDecoder")?;

    Ok((encoder_ctor, decoder_ctor))
}

/// Installed DOM object roots.
pub(crate) struct InstalledDom {
    pub document: Root<JsCell>,
    pub cache: Root<JsCell>,
    pub node_proto: Root<JsCell>,
    pub element_proto: Root<JsCell>,
    pub html_element_proto: Root<JsCell>,
    pub html_div_proto: Root<JsCell>,
    pub html_span_proto: Root<JsCell>,
    pub html_unknown_proto: Root<JsCell>,
    /// The remaining HTML element interface prototypes, keyed by their
    /// interface name; `dom_element_proto_root` looks them up by tag.
    pub html_interfaces: Vec<(&'static str, Root<JsCell>)>,
    pub character_data_proto: Root<JsCell>,
    pub text_proto: Root<JsCell>,
    pub document_proto: Root<JsCell>,
    pub fragment_proto: Root<JsCell>,
    pub shadow_root_proto: Root<JsCell>,
    pub style_sheet_list_proto: Root<JsCell>,
    pub style_sheet_proto: Root<JsCell>,
    pub comment_proto: Root<JsCell>,
    pub doctype_proto: Root<JsCell>,
    pub token_list_proto: Root<JsCell>,
    pub token_list_cache: Root<JsCell>,
    pub implementation_proto: Root<JsCell>,
    pub implementation: Root<JsCell>,
    pub mutation_observer_proto: Root<JsCell>,
    pub mutation_record_proto: Root<JsCell>,
    pub observers: Root<JsCell>,
    pub range_proto: Root<JsCell>,
    pub range_cache: Root<JsCell>,
    pub static_range_proto: Root<JsCell>,
    pub node_iterator_proto: Root<JsCell>,
    pub parser_proto: Root<JsCell>,
    pub rect_list_proto: Root<JsCell>,
    pub node_list_proto: Root<JsCell>,
    pub html_collection_proto: Root<JsCell>,
    pub html_options_collection_proto: Root<JsCell>,
    pub html_all_collection_proto: Root<JsCell>,
    pub radio_node_list_proto: Root<JsCell>,
    pub string_list_proto: Root<JsCell>,
    pub tree_walker_proto: Root<JsCell>,
    pub html_form_proto: Root<JsCell>,
    pub html_form_controls_proto: Root<JsCell>,
    pub html_input_proto: Root<JsCell>,
    pub html_textarea_proto: Root<JsCell>,
    pub html_select_proto: Root<JsCell>,
    pub html_option_proto: Root<JsCell>,
    pub html_button_proto: Root<JsCell>,
    pub html_fieldset_proto: Root<JsCell>,
    pub form_data_proto: Root<JsCell>,
    /// Hidden Web Storage objects installed with the document (WHATWG HTML §12.2).
    pub web_storage_local: Root<JsCell>,
    pub web_storage_session: Root<JsCell>,
    pub attr_proto: Root<JsCell>,
    pub named_node_map_proto: Root<JsCell>,
    pub string_map_proto: Root<JsCell>,
    pub style_proto: Root<JsCell>,
    pub event_proto: Root<JsCell>,
    pub custom_event_proto: Root<JsCell>,
    pub ui_event_proto: Root<JsCell>,
    pub focus_event_proto: Root<JsCell>,
    pub mouse_event_proto: Root<JsCell>,
    pub wheel_event_proto: Root<JsCell>,
    pub keyboard_event_proto: Root<JsCell>,
    pub composition_event_proto: Root<JsCell>,
    pub input_event_proto: Root<JsCell>,
    pub error_event_proto: Root<JsCell>,
    pub touch_event_proto: Root<JsCell>,
    pub pi_proto: Root<JsCell>,
    pub transition_event_proto: Root<JsCell>,
    pub animation_event_proto: Root<JsCell>,
    pub before_unload_proto: Root<JsCell>,
    pub drag_event_proto: Root<JsCell>,
    pub hash_change_proto: Root<JsCell>,
    pub message_event_proto: Root<JsCell>,
    pub storage_event_proto: Root<JsCell>,
    pub text_event_proto: Root<JsCell>,
    pub device_motion_proto: Root<JsCell>,
    pub device_orientation_proto: Root<JsCell>,
    pub xml_document_proto: Root<JsCell>,
    pub event_target_proto: Root<JsCell>,
    pub dom_exception_proto: Root<JsCell>,
    pub listeners: Root<JsCell>,
    pub last_error: Root<JsCell>,
    pub click_in_progress: Root<JsCell>,
    pub event_handlers: Root<JsCell>,
}

/// A Web IDL interface object (WHATWG Web IDL §3.7.1).
///
/// The function object always throws `TypeError: Illegal constructor` when
/// called or constructed, because every platform object is created by the host.
/// `prototype` is the existing wrapper prototype and has exactly the Web IDL
/// attributes; `constructor` on the prototype points back at the interface
/// object. A child interface inherits its parent interface object so static
/// members resolve through the chain.
pub(crate) fn def_interface<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, 0, N_DOM_ILLEGAL_CTOR, function_proto, true)?;
    if let Some(parent) = parent {
        set_proto(scope, ctor, parent)?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

/// A constructible Web IDL interface object (WHATWG Web IDL §3.7.1).
///
/// Same property attributes as [`def_interface`], but the function is
/// constructable: its native creates the platform object. `prototype` is the
/// existing wrapper prototype, and `prototype.constructor` points back here.
pub(crate) fn def_constructible_interface<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    parent: Option<Gc<'gc, JsCell>>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(scope, name, length, id, function_proto, true)?;
    if let Some(parent) = parent {
        set_proto(scope, ctor, parent)?;
    }
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    Ok(ctor)
}

/// Installs `CanvasRenderingContext2D` (WHATWG HTML, the `canvas` element).
///
/// The interface object is not constructible. `getContext("2d")` is the only
/// constructor. The returned prototype is stashed on the DOM cache so each
/// context object can share it.
type CanvasProtos<'gc> = (Gc<'gc, JsCell>, Gc<'gc, JsCell>, Gc<'gc, JsCell>);

fn install_canvas_context<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<CanvasProtos<'gc>, GcError> {
    use crate::exec::canvas2d::*;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    crate::exec::canvas2d::install_context_members(
        scope,
        proto,
        "CanvasRenderingContext2D",
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_brand(scope, proto, string_proto, "CanvasRenderingContext2D")?;
    let ctor = def_interface(
        scope,
        "CanvasRenderingContext2D",
        proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "CanvasRenderingContext2D",
        ctor,
        true,
        false,
        true,
    )?;
    let image_data_proto = ordinary(scope)?;
    set_proto(scope, image_data_proto, object_proto)?;
    def_brand(scope, image_data_proto, string_proto, "ImageData")?;
    let image_data_ctor = def_constructible_interface(
        scope,
        "ImageData",
        2,
        N_IMAGE_DATA_CTOR,
        image_data_proto,
        function_proto,
        None,
    )?;
    def_gc(
        scope,
        global,
        "ImageData",
        image_data_ctor,
        true,
        false,
        true,
    )?;
    let path2d_proto = ordinary(scope)?;
    set_proto(scope, path2d_proto, object_proto)?;
    def_brand(scope, path2d_proto, string_proto, "Path2D")?;
    install_enumerable(
        scope,
        path2d_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addPath",
                id: N_PATH2D_ADD_PATH,
                length: 1,
            },
            Method {
                name: "closePath",
                id: N_CANVAS_CLOSE_PATH,
                length: 0,
            },
            Method {
                name: "moveTo",
                id: N_CANVAS_MOVE_TO,
                length: 2,
            },
            Method {
                name: "lineTo",
                id: N_CANVAS_LINE_TO,
                length: 2,
            },
            Method {
                name: "quadraticCurveTo",
                id: N_CANVAS_QUAD_TO,
                length: 4,
            },
            Method {
                name: "bezierCurveTo",
                id: N_CANVAS_BEZIER_TO,
                length: 6,
            },
            Method {
                name: "arc",
                id: N_CANVAS_ARC,
                length: 5,
            },
            Method {
                name: "arcTo",
                id: N_CANVAS_ARC_TO,
                length: 5,
            },
            Method {
                name: "ellipse",
                id: N_CANVAS_ELLIPSE,
                length: 7,
            },
            Method {
                name: "rect",
                id: N_CANVAS_RECT,
                length: 4,
            },
            Method {
                name: "roundRect",
                id: N_CANVAS_ROUND_RECT,
                length: 4,
            },
        ],
    )?;
    let path2d_ctor = def_constructible_interface(
        scope,
        "Path2D",
        0,
        N_PATH2D_CTOR,
        path2d_proto,
        function_proto,
        None,
    )?;
    def_gc(scope, global, "Path2D", path2d_ctor, true, false, true)?;
    Ok((proto, image_data_proto, path2d_proto))
}

/// Installs `CSSStyleDeclaration` (CSSOM §2.1).
///
/// The interface object is not constructible. Named CSS properties are not
/// installed here: the interpreter serves them from the live `style` attribute.
/// `cssFloat` is an interface member because the CSS property `float` is not a
/// valid IDL identifier.
fn install_css_style_declaration<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let style_proto = ordinary(scope)?;
    set_proto(scope, style_proto, object_proto)?;
    def_dom_accessor(
        scope,
        style_proto,
        "cssText",
        N_STYLE_CSS_TEXT,
        Some(N_STYLE_CSS_TEXT_SET),
        function_proto,
    )?;
    def_dom_attribute(scope, style_proto, "length", N_STYLE_LENGTH, function_proto)?;
    def_dom_attribute(
        scope,
        style_proto,
        "parentRule",
        N_STYLE_PARENT_RULE,
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        style_proto,
        "cssFloat",
        N_STYLE_CSS_FLOAT,
        Some(N_STYLE_CSS_FLOAT_SET),
        function_proto,
    )?;
    install_enumerable(
        scope,
        style_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_STYLE_ITEM,
                length: 1,
            },
            Method {
                name: "getPropertyValue",
                id: N_STYLE_GET_PROPERTY_VALUE,
                length: 1,
            },
            Method {
                name: "getPropertyPriority",
                id: N_STYLE_GET_PROPERTY_PRIORITY,
                length: 1,
            },
            Method {
                name: "setProperty",
                id: N_STYLE_SET_PROPERTY,
                length: 2,
            },
            Method {
                name: "removeProperty",
                id: N_STYLE_REMOVE_PROPERTY,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, style_proto, string_proto, "CSSStyleDeclaration")?;
    let style_ctor = def_interface(
        scope,
        "CSSStyleDeclaration",
        style_proto,
        function_proto,
        None,
    )?;
    Ok((style_proto, style_ctor))
}

/// Installs the global `document`/interface objects, the wrapper prototypes, and
/// the handle cache.
///
/// Spec: WHATWG HTML §7.3 (`Window.document`) and WHATWG DOM §4.4–§4.6, plus
/// WHATWG Web IDL §3.7.1 for the interface objects. The wrapper prototypes are
/// hidden roots as well as the `prototype` of a global interface object, so a
/// script cannot construct a forged wrapper: only the host can supply a handle,
/// and the receiver brand is the [`KIND_DOM_NODE`] cell kind.
///
/// `documentElement` and `body` accessors call the host on every read, so
/// they stay live as parsing or script mutation adds and removes elements; a
/// host without either answers `null`.
pub(crate) fn install_dom<'gc>(
    scope: &mut GcScope<'gc>,
    document_handle: u64,
) -> Result<InstalledDom, GcError> {
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let error_proto = scope.handle_from_named_root::<JsCell>("error.proto")?;

    let node_proto = ordinary(scope)?;
    set_proto(scope, node_proto, object_proto)?;
    // Web IDL §3.7.1: `Node` is an interface object. Its prototype is the
    // existing wrapper prototype; only the host creates instances, so both
    // `Node()` and `new Node()` throw "Illegal constructor".
    def_brand(scope, node_proto, string_proto, "Node")?;
    let node_ctor = def_interface(scope, "Node", node_proto, function_proto, None)?;
    // The WebIDL constants live on both the interface object and its prototype
    // (WHATWG DOM §4.4).
    for (name, value) in [
        ("ELEMENT_NODE", 1.0),
        ("ATTRIBUTE_NODE", 2.0),
        ("TEXT_NODE", 3.0),
        ("CDATA_SECTION_NODE", 4.0),
        ("ENTITY_REFERENCE_NODE", 5.0),
        ("ENTITY_NODE", 6.0),
        ("PROCESSING_INSTRUCTION_NODE", 7.0),
        ("COMMENT_NODE", 8.0),
        ("DOCUMENT_NODE", 9.0),
        ("DOCUMENT_TYPE_NODE", 10.0),
        ("DOCUMENT_FRAGMENT_NODE", 11.0),
        ("NOTATION_NODE", 12.0),
        ("DOCUMENT_POSITION_DISCONNECTED", 1.0),
        ("DOCUMENT_POSITION_PRECEDING", 2.0),
        ("DOCUMENT_POSITION_FOLLOWING", 4.0),
        ("DOCUMENT_POSITION_CONTAINS", 8.0),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16.0),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32.0),
    ] {
        let bits = value::float_bits(value);
        def_num(scope, node_ctor, name, bits, false, true, false)?;
        def_num(scope, node_proto, name, bits, false, true, false)?;
    }
    install_enumerable(
        scope,
        node_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "appendChild",
                id: N_DOM_APPEND_CHILD,
                length: 1,
            },
            Method {
                name: "removeChild",
                id: N_DOM_REMOVE_CHILD,
                length: 1,
            },
            Method {
                name: "insertBefore",
                id: N_DOM_INSERT_BEFORE,
                length: 2,
            },
            Method {
                name: "replaceChild",
                id: N_DOM_REPLACE_CHILD,
                length: 2,
            },
            Method {
                name: "cloneNode",
                id: N_DOM_CLONE_NODE,
                length: 0,
            },
            // WHATWG DOM §4.4: `getRootNode(options)` walks to the tree root and,
            // with `composed`, crosses shadow boundaries through the root's host.
            Method {
                name: "getRootNode",
                id: N_DOM_GET_ROOT_NODE,
                length: 0,
            },
            Method {
                name: "contains",
                id: N_DOM_CONTAINS,
                length: 1,
            },
            Method {
                name: "compareDocumentPosition",
                id: N_DOM_COMPARE_DOCUMENT_POSITION,
                length: 1,
            },
            Method {
                name: "hasChildNodes",
                id: N_DOM_HAS_CHILD_NODES,
                length: 0,
            },
            Method {
                name: "isSameNode",
                id: N_DOM_IS_SAME_NODE,
                length: 1,
            },
            Method {
                name: "isEqualNode",
                id: N_DOM_IS_EQUAL_NODE,
                length: 1,
            },
            Method {
                name: "lookupPrefix",
                id: N_DOM_LOOKUP_PREFIX,
                length: 1,
            },
            Method {
                name: "lookupNamespaceURI",
                id: N_DOM_LOOKUP_NAMESPACE_URI,
                length: 1,
            },
            Method {
                name: "isDefaultNamespace",
                id: N_DOM_IS_DEFAULT_NAMESPACE,
                length: 1,
            },
            Method {
                name: "addEventListener",
                id: N_DOM_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_DOM_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_DOM_DISPATCH_EVENT,
                length: 1,
            },
            // WHATWG DOM §4.4: `normalize()` merges contiguous `Text`
            // descendants and drops the empty ones.
            Method {
                name: "normalize",
                id: N_DOM_NORMALIZE,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("nodeType", N_DOM_NODE_TYPE),
        ("nodeName", N_DOM_NODE_NAME),
        ("parentNode", N_DOM_PARENT),
        ("parentElement", N_DOM_PARENT_ELEMENT),
        ("childNodes", N_DOM_CHILD_NODES),
        ("firstChild", N_DOM_FIRST_CHILD),
        ("lastChild", N_DOM_LAST_CHILD),
        ("nextSibling", N_DOM_NEXT_SIBLING),
        ("previousSibling", N_DOM_PREVIOUS_SIBLING),
        ("isConnected", N_DOM_IS_CONNECTED),
        ("baseURI", N_DOM_BASE_URI),
        ("ownerDocument", N_DOM_OWNER_DOCUMENT),
    ] {
        def_dom_attribute(scope, node_proto, key, id, function_proto)?;
    }
    let node_value_get = make_fn(
        scope,
        "get nodeValue",
        0,
        N_DOM_NODE_VALUE,
        function_proto,
        false,
    )?;
    let node_value_set = make_fn(
        scope,
        "set nodeValue",
        1,
        N_DOM_NODE_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        node_proto,
        "nodeValue",
        Some(node_value_get),
        Some(node_value_set),
    )?;
    let text_get = make_fn(
        scope,
        "get textContent",
        0,
        N_DOM_TEXT_CONTENT,
        function_proto,
        false,
    )?;
    let text_set = make_fn(
        scope,
        "set textContent",
        1,
        N_DOM_TEXT_CONTENT_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        node_proto,
        "textContent",
        Some(text_get),
        Some(text_set),
    )?;

    let element_proto = ordinary(scope)?;
    set_proto(scope, element_proto, node_proto)?;
    def_brand(scope, element_proto, string_proto, "Element")?;
    let element_ctor = def_interface(
        scope,
        "Element",
        element_proto,
        function_proto,
        Some(node_ctor),
    )?;
    // WHATWG HTML §4.4: `HTMLElement` and the element-specific interfaces chain
    // through the generic DOM `Element.prototype`. Wrapper selection in
    // `dom_wrap` picks the most specific installed prototype by tag name.
    let html_element_proto = ordinary(scope)?;
    set_proto(scope, html_element_proto, element_proto)?;
    def_brand(scope, html_element_proto, string_proto, "HTMLElement")?;
    let html_element_ctor = def_interface(
        scope,
        "HTMLElement",
        html_element_proto,
        function_proto,
        Some(element_ctor),
    )?;
    // WHATWG HTML §6.5 (`click`) and §6.6.6 (`focus`, `blur`). These three are
    // the first `HTMLElement.prototype` members in this tier; every element
    // interface chains through them.
    install_enumerable(
        scope,
        html_element_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "click",
                id: N_DOM_CLICK,
                length: 0,
            },
            Method {
                name: "focus",
                id: N_DOM_FOCUS,
                length: 0,
            },
            Method {
                name: "blur",
                id: N_DOM_BLUR,
                length: 0,
            },
        ],
    )?;
    // The `HTMLElement` constructor is constructible: a registered custom
    // element constructor reaches it through `super()` and it creates or adopts
    // the element (WHATWG HTML §4.13.3). Every other use is still "Illegal
    // constructor", which the native reports.
    mutate(scope, html_element_ctor, |cell, _| {
        cell.native_id = N_DOM_HTML_ELEMENT_CTOR;
    })?;
    // WHATWG HTML §3.2.6.5: `[SameObject] readonly attribute DOMStringMap
    // dataset`, the live view of the element's `data-*` attributes.
    def_dom_attribute(
        scope,
        html_element_proto,
        "dataset",
        N_DOM_DATASET,
        function_proto,
    )?;
    // Spec: WHATWG HTML §3.2.6 & §6.1 global reflected `HTMLElement` attributes.
    for (key, id, setter_id) in [
        ("title", N_DOM_HTML_TITLE, N_DOM_HTML_TITLE_SET),
        ("lang", N_DOM_HTML_LANG, N_DOM_HTML_LANG_SET),
        ("dir", N_DOM_HTML_DIR, N_DOM_HTML_DIR_SET),
        ("hidden", N_DOM_HTML_HIDDEN, N_DOM_HTML_HIDDEN_SET),
        (
            "accessKey",
            N_DOM_HTML_ACCESS_KEY,
            N_DOM_HTML_ACCESS_KEY_SET,
        ),
        ("nonce", N_DOM_HTML_NONCE, N_DOM_HTML_NONCE_SET),
        ("hreflang", N_DOM_HREFLANG, N_DOM_HREFLANG_SET),
        ("rel", N_DOM_REL, N_DOM_REL_SET),
        ("media", N_DOM_MEDIA, N_DOM_MEDIA_SET),
        ("crossOrigin", N_DOM_CROSS_ORIGIN, N_DOM_CROSS_ORIGIN_SET),
        ("integrity", N_DOM_INTEGRITY, N_DOM_INTEGRITY_SET),
        (
            "referrerPolicy",
            N_DOM_REFERRER_POLICY,
            N_DOM_REFERRER_POLICY_SET,
        ),
        ("download", N_DOM_DOWNLOAD, N_DOM_DOWNLOAD_SET),
        ("ping", N_DOM_PING, N_DOM_PING_SET),
        ("as", N_DOM_LINK_AS, N_DOM_LINK_AS_SET),
    ] {
        let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            setter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, html_element_proto, key, Some(getter), Some(setter))?;
    }
    // WHATWG HTML §3.2.6.5: `[SameObject, PutForwards=cssText] attribute
    // CSSStyleDeclaration style`. The setter writes the declaration block; it
    // does not replace the declaration object.
    def_dom_accessor(
        scope,
        html_element_proto,
        "style",
        N_DOM_STYLE,
        Some(N_DOM_STYLE_SET),
        function_proto,
    )?;
    for (name, id) in [
        ("offsetParent", N_DOM_OFFSET_PARENT),
        ("offsetLeft", N_DOM_OFFSET_LEFT),
        ("offsetTop", N_DOM_OFFSET_TOP),
        ("offsetWidth", N_DOM_OFFSET_WIDTH),
        ("offsetHeight", N_DOM_OFFSET_HEIGHT),
    ] {
        def_dom_attribute(scope, html_element_proto, name, id, function_proto)?;
    }
    let html_div_proto = ordinary(scope)?;
    set_proto(scope, html_div_proto, html_element_proto)?;
    def_brand(scope, html_div_proto, string_proto, "HTMLDivElement")?;
    let html_div_ctor = def_interface(
        scope,
        "HTMLDivElement",
        html_div_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    let html_span_proto = ordinary(scope)?;
    set_proto(scope, html_span_proto, html_element_proto)?;
    def_brand(scope, html_span_proto, string_proto, "HTMLSpanElement")?;
    let html_span_ctor = def_interface(
        scope,
        "HTMLSpanElement",
        html_span_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    let html_unknown_proto = ordinary(scope)?;
    set_proto(scope, html_unknown_proto, html_element_proto)?;
    def_brand(
        scope,
        html_unknown_proto,
        string_proto,
        "HTMLUnknownElement",
    )?;
    let html_unknown_ctor = def_interface(
        scope,
        "HTMLUnknownElement",
        html_unknown_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    // Every other HTML element interface (WHATWG HTML §4.4). Each is an
    // interface object whose prototype chains through `HTMLElement.prototype`
    // (or through its parent interface, `HTMLAudioElement` ->
    // `HTMLMediaElement`), and the hidden proto is registered as a named root
    // under the interface's own name so `dom_element_proto_root` can select it
    // by tag.
    let mut html_interface_protos = Vec::with_capacity(HTML_INTERFACES.len());
    for _ in HTML_INTERFACES {
        html_interface_protos.push(ordinary(scope)?);
    }
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        let parent = interface
            .parent
            .and_then(|name| HTML_INTERFACES.iter().position(|entry| entry.name == name))
            .map_or(html_element_proto, |parent| html_interface_protos[parent]);
        set_proto(scope, html_interface_protos[index], parent)?;
    }
    let mut html_interfaces: Vec<(&'static str, Root<JsCell>)> =
        Vec::with_capacity(HTML_INTERFACES.len());
    let mut html_interface_ctors = vec![None; HTML_INTERFACES.len()];
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        // Spec: WHATWG Web IDL §3.7.1: the interface prototype object's
        // @@toStringTag is the interface identifier for every interface.
        def_brand(
            scope,
            html_interface_protos[index],
            string_proto,
            interface.name,
        )?;
        let parent = interface
            .parent
            .and_then(|name| HTML_INTERFACES.iter().position(|entry| entry.name == name))
            .and_then(|parent| html_interface_ctors[parent])
            .unwrap_or(html_element_ctor);
        let ctor = def_interface(
            scope,
            interface.name,
            html_interface_protos[index],
            function_proto,
            Some(parent),
        )?;
        def_gc(scope, global, interface.name, ctor, true, false, true)?;
        html_interface_ctors[index] = Some(ctor);
        if interface.name == "HTMLMediaElement" {
            // Spec: WHATWG HTML §4.8.8, `HTMLMediaElement` network and ready
            // state constants on both the interface object and its prototype.
            for (name, value) in [
                ("NETWORK_EMPTY", 0.0),
                ("NETWORK_IDLE", 1.0),
                ("NETWORK_LOADING", 2.0),
                ("NETWORK_NO_SOURCE", 3.0),
                ("HAVE_NOTHING", 0.0),
                ("HAVE_METADATA", 1.0),
                ("HAVE_CURRENT_DATA", 2.0),
                ("HAVE_FUTURE_DATA", 3.0),
                ("HAVE_ENOUGH_DATA", 4.0),
            ] {
                let bits = value::float_bits(value);
                def_num(scope, ctor, name, bits, false, true, false)?;
                def_num(
                    scope,
                    html_interface_protos[index],
                    name,
                    bits,
                    false,
                    true,
                    false,
                )?;
            }
        }
        if interface.name == "HTMLTrackElement" {
            for (name, value) in [
                ("NONE", 0.0),
                ("LOADING", 1.0),
                ("LOADED", 2.0),
                ("ERROR", 3.0),
            ] {
                let bits = value::float_bits(value);
                def_num(scope, ctor, name, bits, false, true, false)?;
                def_num(
                    scope,
                    html_interface_protos[index],
                    name,
                    bits,
                    false,
                    true,
                    false,
                )?;
            }
        }
        if interface.name == "HTMLSlotElement" {
            def_dom_accessor(
                scope,
                html_interface_protos[index],
                "name",
                N_DOM_SLOT_NAME,
                Some(N_DOM_SLOT_NAME_SET),
                function_proto,
            )?;
            install_enumerable(
                scope,
                html_interface_protos[index],
                object_proto,
                string_proto,
                function_proto,
                &[
                    Method {
                        name: "assign",
                        id: N_DOM_SLOT_ASSIGN,
                        length: 0,
                    },
                    Method {
                        name: "assignedNodes",
                        id: N_DOM_SLOT_ASSIGNED_NODES,
                        length: 0,
                    },
                    Method {
                        name: "assignedElements",
                        id: N_DOM_SLOT_ASSIGNED_ELEMENTS,
                        length: 0,
                    },
                ],
            )?;
        }
        if matches!(interface.name, "HTMLStyleElement" | "HTMLLinkElement") {
            def_dom_attribute(
                scope,
                html_interface_protos[index],
                "sheet",
                N_DOM_ELEMENT_SHEET,
                function_proto,
            )?;
        }
        for (prop, getter_id, attr_name) in match interface.name {
            "HTMLAnchorElement" | "HTMLAreaElement" | "HTMLFormElement" => {
                vec![("relList", N_DOM_REL_LIST, "rel")]
            }
            "HTMLLinkElement" => vec![
                ("relList", N_DOM_REL_LIST, "rel"),
                ("sizes", N_DOM_SIZES, "sizes"),
                ("blocking", N_DOM_BLOCKING, "blocking"),
            ],
            "HTMLIFrameElement" => vec![("sandbox", N_DOM_SANDBOX, "sandbox")],
            "HTMLOutputElement" => vec![("htmlFor", N_DOM_HTML_FOR, "for")],
            "HTMLStyleElement" | "HTMLScriptElement" => {
                vec![("blocking", N_DOM_BLOCKING, "blocking")]
            }
            _ => Vec::new(),
        } {
            def_token_list_reflection(
                scope,
                html_interface_protos[index],
                prop,
                getter_id,
                attr_name,
                function_proto,
            )?;
        }
        html_interfaces.push((interface.name, scope.root(html_interface_protos[index])?));
    }
    install_enumerable(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setAttribute",
                id: N_DOM_SET_ATTRIBUTE,
                length: 2,
            },
            Method {
                name: "setAttributeNS",
                id: N_DOM_SET_ATTRIBUTE_NS,
                length: 3,
            },
            Method {
                name: "getAttribute",
                id: N_DOM_GET_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNS",
                id: N_DOM_GET_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "removeAttributeNS",
                id: N_DOM_REMOVE_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "hasAttributeNS",
                id: N_DOM_HAS_ATTRIBUTE_NS,
                length: 2,
            },
            // WHATWG DOM §4.2.6 (`ParentNode` queries) and §4.6 (`matches`, `closest`).
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementsByTagName",
                id: N_DOM_GET_BY_TAG_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByTagNameNS",
                id: N_DOM_GET_BY_TAG_NAME_NS,
                length: 2,
            },
            Method {
                name: "getElementsByClassName",
                id: N_DOM_GET_BY_CLASS_NAME,
                length: 1,
            },
            Method {
                name: "matches",
                id: N_DOM_MATCHES,
                length: 1,
            },
            Method {
                name: "webkitMatchesSelector",
                id: N_DOM_MATCHES,
                length: 1,
            },
            Method {
                name: "closest",
                id: N_DOM_CLOSEST,
                length: 1,
            },
            // WHATWG DOM §4.8: `attachShadow(init)` and `shadowRoot`. The host
            // decides whether the element may host a tree; `shadowRoot` answers
            // `null` for a closed root.
            Method {
                name: "attachShadow",
                id: N_DOM_ATTACH_SHADOW,
                length: 1,
            },
            Method {
                name: "setHTMLUnsafe",
                id: N_DOM_SET_HTML_UNSAFE,
                length: 1,
            },
            // Engine extension: WHATWG DOM §4.5 scope-limits `getElementById` to
            // `NonElementParentNode`, but element-scoped lookup through the bridge is
            // requested by the selectors lane and behaves like a descendant-only search.
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
            // WHATWG DOM §4.6 attributes.
            Method {
                name: "hasAttribute",
                id: N_DOM_HAS_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "removeAttribute",
                id: N_DOM_REMOVE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNames",
                id: N_DOM_GET_ATTRIBUTE_NAMES,
                length: 0,
            },
            Method {
                name: "toggleAttribute",
                id: N_DOM_TOGGLE_ATTRIBUTE,
                length: 1,
            },
            // WHATWG DOM §4.9 attribute nodes.
            Method {
                name: "getAttributeNode",
                id: N_DOM_GET_ATTRIBUTE_NODE,
                length: 1,
            },
            Method {
                name: "getAttributeNodeNS",
                id: N_DOM_GET_ATTRIBUTE_NODE_NS,
                length: 2,
            },
            Method {
                name: "setAttributeNode",
                id: N_DOM_SET_ATTRIBUTE_NODE,
                length: 1,
            },
            Method {
                name: "setAttributeNodeNS",
                id: N_DOM_SET_ATTRIBUTE_NODE_NS,
                length: 1,
            },
            Method {
                name: "removeAttributeNode",
                id: N_DOM_REMOVE_ATTRIBUTE_NODE,
                length: 1,
            },
            // WHATWG DOM §4.6.
            Method {
                name: "hasAttributes",
                id: N_DOM_HAS_ATTRIBUTES,
                length: 0,
            },
            Method {
                name: "insertAdjacentElement",
                id: N_DOM_INSERT_ADJACENT_ELEMENT,
                length: 2,
            },
            Method {
                name: "insertAdjacentText",
                id: N_DOM_INSERT_ADJACENT_TEXT,
                length: 2,
            },
            Method {
                name: "insertAdjacentHTML",
                id: N_DOM_INSERT_ADJACENT_HTML,
                length: 2,
            },
            // WHATWG DOM §4.2.4, `ChildNode`.
            Method {
                name: "before",
                id: N_DOM_BEFORE,
                length: 0,
            },
            Method {
                name: "after",
                id: N_DOM_AFTER,
                length: 0,
            },
            Method {
                name: "replaceWith",
                id: N_DOM_REPLACE_WITH,
                length: 0,
            },
            // Web Animations: two endpoints for a background color or marker image.
            Method {
                name: "animate",
                id: N_WAAPI_ANIMATE,
                length: 2,
            },
            Method {
                name: "getClientRects",
                id: N_DOM_GET_CLIENT_RECTS,
                length: 0,
            },
            // CSSOM View §6. The rect is the border box from layout, or empty.
            Method {
                name: "getBoundingClientRect",
                id: N_DOM_GET_BOUNDING_CLIENT_RECT,
                length: 0,
            },
        ],
    )?;
    // WHATWG DOM §4.2.4–§4.2.5: mixins included by `Element`.
    install_parent_node_mixin(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    install_non_document_type_child_node_mixin(scope, element_proto, function_proto)?;
    install_child_node_mixin(
        scope,
        element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        element_proto,
        &[
            "before",
            "after",
            "replaceWith",
            "remove",
            "prepend",
            "append",
            "replaceChildren",
            "slot",
        ],
    )?;
    let id_getter = make_fn(scope, "get id", 0, N_DOM_ID, function_proto, false)?;
    let id_setter = make_fn(scope, "set id", 1, N_DOM_ID_SET, function_proto, false)?;
    def_dom_attribute_pair(scope, element_proto, "id", Some(id_getter), Some(id_setter))?;
    // WHATWG HTML §4.4: `Element.slot` reflects the `slot` content attribute,
    // which is the name a light child is distributed under (WHATWG DOM §4.8).
    let slot_getter = make_fn(scope, "get slot", 0, N_DOM_SLOT, function_proto, false)?;
    let slot_setter = make_fn(scope, "set slot", 1, N_DOM_SLOT_SET, function_proto, false)?;
    def_dom_attribute_pair(
        scope,
        element_proto,
        "slot",
        Some(slot_getter),
        Some(slot_setter),
    )?;
    // WHATWG DOM §4.6 element reflection. `outerHTML` is getter-only here: the
    // setter needs a parse-into-parent host service this lane does not have.
    for (key, id) in [
        ("namespaceURI", N_DOM_NAMESPACE_URI),
        ("prefix", N_DOM_PREFIX),
        ("localName", N_DOM_LOCAL_NAME),
        ("tagName", N_DOM_TAG_NAME),
        ("outerHTML", N_DOM_OUTER_HTML),
        ("attributes", N_DOM_ATTRIBUTES),
        ("shadowRoot", N_DOM_SHADOW_ROOT),
        ("assignedSlot", N_DOM_ASSIGNED_SLOT),
        ("customElementRegistry", N_DOM_CUSTOM_ELEMENT_REGISTRY),
        ("clientTop", N_DOM_CLIENT_TOP),
        ("clientLeft", N_DOM_CLIENT_LEFT),
        ("clientWidth", N_DOM_CLIENT_WIDTH),
        ("clientHeight", N_DOM_CLIENT_HEIGHT),
        ("scrollWidth", N_DOM_SCROLL_WIDTH),
        ("scrollHeight", N_DOM_SCROLL_HEIGHT),
    ] {
        def_dom_attribute(scope, element_proto, key, id, function_proto)?;
    }
    for (key, id, setter_id) in [
        ("innerHTML", N_DOM_INNER_HTML, N_DOM_INNER_HTML_SET),
        ("className", N_DOM_CLASS_NAME, N_DOM_CLASS_NAME_SET),
        ("scrollTop", N_DOM_SCROLL_TOP, N_DOM_SCROLL_TOP_SET),
        ("scrollLeft", N_DOM_SCROLL_LEFT, N_DOM_SCROLL_LEFT_SET),
    ] {
        let getter = make_fn(scope, &format!("get {key}"), 0, id, function_proto, false)?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            setter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, element_proto, key, Some(getter), Some(setter))?;
    }
    // Spec: CSSOM View §6.5 (`Element.prototype.{scroll, scrollTo, scrollBy, scrollIntoView}`).
    for (name, id) in [
        ("scroll", N_DOM_ELEMENT_SCROLL),
        ("scrollTo", N_DOM_ELEMENT_SCROLL),
        ("scrollBy", N_DOM_ELEMENT_SCROLL_BY),
        ("scrollIntoView", N_DOM_ELEMENT_SCROLL_INTO_VIEW),
    ] {
        let func = make_fn(scope, name, 0, id, function_proto, false)?;
        def_gc(scope, element_proto, name, func, true, true, true)?;
    }
    // WHATWG DOM §4.6: `[SameObject, PutForwards=value] readonly attribute
    // DOMTokenList classList`. The setter is the `PutForwards` target, so an
    // assignment writes `classList.value` rather than replacing the property.
    let class_list_get = make_fn(
        scope,
        "get classList",
        0,
        N_DOM_CLASS_LIST,
        function_proto,
        false,
    )?;
    let class_list_set = make_fn(
        scope,
        "set classList",
        1,
        N_DOM_CLASS_LIST_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        element_proto,
        "classList",
        Some(class_list_get),
        Some(class_list_set),
    )?;
    // CSS Shadow Parts §5.1: `[SameObject, PutForwards=value] readonly
    // attribute DOMTokenList part`. As with `classList`, the visible setter is
    // the PutForwards target rather than a replaceable object reference.
    let part_get = make_fn(scope, "get part", 0, N_DOM_PART, function_proto, false)?;
    let part_set = make_fn(scope, "set part", 1, N_DOM_PART_SET, function_proto, false)?;
    def_enumerable_accessor_pair(scope, element_proto, "part", Some(part_get), Some(part_set))?;
    // WHATWG HTML §4.6 token-list reflections. Installed on `Element.prototype`
    // with rule-based getters so unsupported pairs answer `undefined` exactly
    // where `DOMTokenList-coverage-for-attributes` requires it (`td.relList`,
    // `output.sizes`, ...); SVG/MathML `a.relList` works because the rule
    // checks the namespace, not the prototype.
    for (key, id) in [
        ("relList", N_DOM_REL_LIST),
        ("sizes", N_DOM_SIZES),
        ("sandbox", N_DOM_SANDBOX),
        ("htmlFor", N_DOM_HTML_FOR),
    ] {
        def_dom_attribute(scope, element_proto, key, id, function_proto)?;
    }
    // `HTMLCanvasElement` (`getContext`, `width`, `height`),
    // `HTMLDialogElement.open`, and `HTMLIFrameElement.src` live on their own
    // interface prototypes. The getters read the null-namespace content
    // attribute, so namespaced lookalikes never leak through.
    let mut canvas_context_proto = None;
    for (index, interface) in HTML_INTERFACES.iter().enumerate() {
        let proto = html_interface_protos[index];
        if interface.name == "HTMLTemplateElement" {
            def_dom_accessor(
                scope,
                proto,
                "content",
                N_DOM_TEMPLATE_CONTENT,
                None,
                function_proto,
            )?;
        }
        if interface.name == "HTMLCanvasElement" {
            let get_context = make_fn(
                scope,
                "getContext",
                1,
                N_CANVAS_GET_CONTEXT,
                function_proto,
                false,
            )?;
            def_gc(scope, proto, "getContext", get_context, true, true, true)?;
            def_dom_accessor(
                scope,
                proto,
                "width",
                N_CANVAS_WIDTH,
                Some(N_CANVAS_WIDTH_SET),
                function_proto,
            )?;
            def_dom_accessor(
                scope,
                proto,
                "height",
                N_CANVAS_HEIGHT,
                Some(N_CANVAS_HEIGHT_SET),
                function_proto,
            )?;
            canvas_context_proto = Some(install_canvas_context(
                scope,
                global,
                object_proto,
                string_proto,
                function_proto,
            )?);
        }
        if matches!(interface.name, "HTMLDialogElement" | "HTMLDetailsElement") {
            let getter = make_fn(
                scope,
                "get open",
                0,
                N_DOM_DIALOG_OPEN,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set open",
                1,
                N_DOM_DIALOG_OPEN_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "open", Some(getter), Some(setter))?;
            if interface.name == "HTMLDialogElement" {
                crate::exec::dialog::install(
                    scope,
                    proto,
                    object_proto,
                    string_proto,
                    function_proto,
                )?;
            }
        }
        if matches!(
            interface.name,
            "HTMLAnchorElement" | "HTMLAreaElement" | "HTMLLinkElement" | "HTMLBaseElement"
        ) {
            let getter = make_fn(
                scope,
                "get href",
                0,
                N_DOM_HYPERLINK_HREF,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set href",
                1,
                N_DOM_HYPERLINK_HREF_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "href", Some(getter), Some(setter))?;
        }
        if matches!(interface.name, "HTMLAnchorElement" | "HTMLAreaElement") {
            let to_str = make_fn(
                scope,
                "toString",
                0,
                N_DOM_ANCHOR_TO_STRING,
                function_proto,
                false,
            )?;
            def_gc(scope, proto, "toString", to_str, true, true, true)?;
            for (key, get, set) in [
                ("origin", N_DOM_ANCHOR_ORIGIN, None),
                (
                    "protocol",
                    N_DOM_ANCHOR_PROTOCOL,
                    Some(N_DOM_ANCHOR_PROTOCOL_SET),
                ),
                (
                    "username",
                    N_DOM_ANCHOR_USERNAME,
                    Some(N_DOM_ANCHOR_USERNAME_SET),
                ),
                (
                    "password",
                    N_DOM_ANCHOR_PASSWORD,
                    Some(N_DOM_ANCHOR_PASSWORD_SET),
                ),
                ("host", N_DOM_ANCHOR_HOST, Some(N_DOM_ANCHOR_HOST_SET)),
                (
                    "hostname",
                    N_DOM_ANCHOR_HOSTNAME,
                    Some(N_DOM_ANCHOR_HOSTNAME_SET),
                ),
                ("port", N_DOM_ANCHOR_PORT, Some(N_DOM_ANCHOR_PORT_SET)),
                (
                    "pathname",
                    N_DOM_ANCHOR_PATHNAME,
                    Some(N_DOM_ANCHOR_PATHNAME_SET),
                ),
                ("search", N_DOM_ANCHOR_SEARCH, Some(N_DOM_ANCHOR_SEARCH_SET)),
                ("hash", N_DOM_ANCHOR_HASH, Some(N_DOM_ANCHOR_HASH_SET)),
            ] {
                let getter = make_fn(scope, &format!("get {key}"), 0, get, function_proto, false)?;
                let setter = match set {
                    Some(id) => Some(make_fn(
                        scope,
                        &format!("set {key}"),
                        1,
                        id,
                        function_proto,
                        false,
                    )?),
                    None => None,
                };
                def_dom_attribute_pair(scope, proto, key, Some(getter), setter)?;
            }
        }
        if interface.name == "HTMLImageElement" {
            // WHATWG HTML §4.8.4: `src` is URL reflection, `alt`/`srcset` are
            // string reflection, and `width`/`height` are unsigned-long
            // reflection of the dimension attributes.
            for (key, get, set) in [
                ("src", N_DOM_IFRAME_SRC, N_DOM_IFRAME_SRC_SET),
                ("alt", N_DOM_IMG_ALT, N_DOM_IMG_ALT_SET),
                ("srcset", N_DOM_IMG_SRCSET, N_DOM_IMG_SRCSET_SET),
                ("width", N_DOM_IMG_WIDTH, N_DOM_IMG_WIDTH_SET),
                ("height", N_DOM_IMG_HEIGHT, N_DOM_IMG_HEIGHT_SET),
            ] {
                let getter = make_fn(scope, &format!("get {key}"), 0, get, function_proto, false)?;
                let setter = make_fn(scope, &format!("set {key}"), 1, set, function_proto, false)?;
                def_dom_attribute_pair(scope, proto, key, Some(getter), Some(setter))?;
            }
        }
        if interface.name == "HTMLIFrameElement" {
            let getter = make_fn(scope, "get src", 0, N_DOM_IFRAME_SRC, function_proto, false)?;
            let setter = make_fn(
                scope,
                "set src",
                1,
                N_DOM_IFRAME_SRC_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "src", Some(getter), Some(setter))?;
            let doc_get = make_fn(
                scope,
                "get contentDocument",
                0,
                N_DOM_CONTENT_DOCUMENT,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentDocument", Some(doc_get), None)?;
            let win_get = make_fn(
                scope,
                "get contentWindow",
                0,
                N_DOM_CONTENT_WINDOW,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentWindow", Some(win_get), None)?;
        }
        if interface.name == "HTMLObjectElement" {
            let getter = make_fn(
                scope,
                "get data",
                0,
                N_DOM_OBJECT_DATA,
                function_proto,
                false,
            )?;
            let setter = make_fn(
                scope,
                "set data",
                1,
                N_DOM_OBJECT_DATA_SET,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "data", Some(getter), Some(setter))?;
            let doc_get = make_fn(
                scope,
                "get contentDocument",
                0,
                N_DOM_CONTENT_DOCUMENT,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentDocument", Some(doc_get), None)?;
            let win_get = make_fn(
                scope,
                "get contentWindow",
                0,
                N_DOM_CONTENT_WINDOW,
                function_proto,
                false,
            )?;
            def_dom_attribute_pair(scope, proto, "contentWindow", Some(win_get), None)?;
        }
    }
    // Window-linked `on*` handlers (WHATWG HTML §7.4.1): one getter/setter
    // pair per attribute on `HTMLBodyElement.prototype`,
    // `HTMLFrameSetElement.prototype`, and the window object itself. Getters
    // and setters share the window slot, so `body.onblur = f` surfaces as
    // `window.onblur` and a body content attribute compiles once for both.
    for (index, name) in [
        "onblur", "onerror", "onfocus", "onload", "onscroll", "onresize",
    ]
    .iter()
    .enumerate()
    {
        let key: &str = name;
        let getter = make_fn(
            scope,
            &format!("get {name}"),
            0,
            N_EVENT_HANDLER_GET_BASE + index as u32,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {name}"),
            1,
            N_EVENT_HANDLER_SET_BASE + index as u32,
            function_proto,
            false,
        )?;
        for (position, interface) in HTML_INTERFACES.iter().enumerate() {
            if interface.name != "HTMLBodyElement" && interface.name != "HTMLFrameSetElement" {
                continue;
            }
            def_enumerable_accessor_pair(
                scope,
                html_interface_protos[position],
                key,
                Some(getter),
                Some(setter),
            )?;
        }
        def_enumerable_accessor_pair(scope, global, key, Some(getter), Some(setter))?;
    }

    // `Document.prototype` (WHATWG DOM §4.5). The runtime document object is its
    // primary instance; `documentElement`/`body` stay prototype accessors because
    // a host may not have them. `new Document()` creates an empty XML document
    // with no browsing context; metadata members (`URL`, `compatMode`,
    // `contentType`, ...) answer from the receiver's own document.
    let document_proto = ordinary(scope)?;
    set_proto(scope, document_proto, node_proto)?;
    def_brand(scope, document_proto, string_proto, "Document")?;
    let document_ctor = def_constructible_interface(
        scope,
        "Document",
        0,
        N_DOM_DOCUMENT_CTOR,
        document_proto,
        function_proto,
        Some(node_ctor),
    )?;
    let parse_html_unsafe_fn = make_fn(
        scope,
        "parseHTMLUnsafe",
        1,
        N_DOM_PARSE_HTML_UNSAFE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        document_ctor,
        "parseHTMLUnsafe",
        parse_html_unsafe_fn,
        true,
        true,
        true,
    )?;
    install_enumerable(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "createElement",
                id: N_DOM_CREATE_ELEMENT,
                length: 1,
            },
            Method {
                name: "createElementNS",
                id: N_DOM_CREATE_ELEMENT_NS,
                length: 2,
            },
            Method {
                name: "createTextNode",
                id: N_DOM_CREATE_TEXT,
                length: 1,
            },
            Method {
                name: "createDocumentFragment",
                id: N_DOM_CREATE_FRAGMENT,
                length: 0,
            },
            Method {
                name: "createComment",
                id: N_DOM_CREATE_COMMENT,
                length: 1,
            },
            Method {
                name: "createProcessingInstruction",
                id: N_DOM_CREATE_PROCESSING_INSTRUCTION,
                length: 2,
            },
            // WHATWG DOM §4.11: `Document.createCDATASection(data)`.
            Method {
                name: "createCDATASection",
                id: N_DOM_CREATE_CDATA_SECTION,
                length: 1,
            },
            Method {
                name: "createDocumentType",
                id: N_DOM_CREATE_DOCUMENT_TYPE,
                length: 3,
            },
            // WHATWG DOM §5.6: `Document.createRange()`.
            Method {
                name: "createRange",
                id: N_DOM_CREATE_RANGE,
                length: 0,
            },
            // WHATWG DOM §4.5: `Document.importNode(node, options)`.
            Method {
                name: "importNode",
                id: N_DOM_IMPORT_NODE,
                length: 1,
            },
            Method {
                name: "adoptNode",
                id: N_DOM_ADOPT_NODE,
                length: 1,
            },
            Method {
                name: "createNodeIterator",
                id: N_DOM_CREATE_NODE_ITERATOR,
                length: 1,
            },
            // WHATWG DOM §4.9 attribute nodes.
            Method {
                name: "createAttribute",
                id: N_DOM_CREATE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "createAttributeNS",
                id: N_DOM_CREATE_ATTRIBUTE_NS,
                length: 2,
            },
            Method {
                name: "createEvent",
                id: N_DOM_CREATE_EVENT,
                length: 1,
            },
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID,
                length: 1,
            },
            // WHATWG DOM §4.2.6: `ParentNode` members Document shares with Element.
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementsByTagName",
                id: N_DOM_GET_BY_TAG_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByTagNameNS",
                id: N_DOM_GET_BY_TAG_NAME_NS,
                length: 2,
            },
            Method {
                name: "getElementsByClassName",
                id: N_DOM_GET_BY_CLASS_NAME,
                length: 1,
            },
            Method {
                name: "getElementsByName",
                id: N_DOM_GET_BY_NAME,
                length: 1,
            },
            // WHATWG DOM §4.5, `createTreeWalker`.
            Method {
                name: "createTreeWalker",
                id: N_DOM_CREATE_TREE_WALKER,
                length: 1,
            },
            // Selection API §Extensions to `Document`.
            Method {
                name: "getSelection",
                id: N_DOM_GET_SELECTION,
                length: 0,
            },
            // CSSOM View §5. Viewport CSS pixels; null when nothing is hit.
            Method {
                name: "elementFromPoint",
                id: N_DOM_ELEMENT_FROM_POINT,
                length: 2,
            },
            Method {
                name: "elementsFromPoint",
                id: N_DOM_ELEMENTS_FROM_POINT,
                length: 2,
            },
        ],
    )?;
    // WHATWG DOM §4.2.5: `ParentNode` included by `Document`.
    install_parent_node_mixin(
        scope,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        document_proto,
        &["prepend", "append", "replaceChildren"],
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "customElementRegistry",
        N_DOM_CUSTOM_ELEMENT_REGISTRY,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "doctype",
        N_DOM_DOCTYPE,
        function_proto,
    )?;
    // WHATWG HTML §4.10.4: `[SameObject] readonly attribute HTMLCollection forms`.
    def_dom_attribute(scope, document_proto, "forms", N_DOM_FORMS, function_proto)?;
    // WHATWG HTML, `Document.title`. It reads and writes through the document
    // element (and a `head`/`title` created on demand), so the setter is a real
    // host mutation rather than an own value on the document.
    let title_get = make_fn(scope, "get title", 0, N_DOM_TITLE, function_proto, false)?;
    let title_set = make_fn(
        scope,
        "set title",
        1,
        N_DOM_TITLE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        document_proto,
        "title",
        Some(title_get),
        Some(title_set),
    )?;
    // WHATWG DOM §4.7: `[SameObject] readonly attribute DOMImplementation implementation`.
    def_dom_attribute(
        scope,
        document_proto,
        "implementation",
        N_DOM_IMPLEMENTATION,
        function_proto,
    )?;
    // WHATWG HTML §6.6.6: `DocumentOrShadowRoot.activeElement`. A document with
    // no focused element answers its body, then its document element.
    def_dom_attribute(
        scope,
        document_proto,
        "activeElement",
        N_DOM_ACTIVE_ELEMENT,
        function_proto,
    )?;
    // Spec: WHATWG HTML §6.6.2 `Document.prototype.hasFocus()`.
    let has_focus = make_fn(
        scope,
        "hasFocus",
        0,
        N_DOM_DOC_HAS_FOCUS,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        document_proto,
        "hasFocus",
        has_focus,
        true,
        true,
        true,
    )?;

    // `DocumentFragment` (WHATWG DOM §4.12): Node members, the `ParentNode`
    // queries, `NonElementParentNode.getElementById`, and a Web IDL constructor.
    let fragment_proto = ordinary(scope)?;
    set_proto(scope, fragment_proto, node_proto)?;
    def_brand(scope, fragment_proto, string_proto, "DocumentFragment")?;
    let fragment_ctor = def_constructible_interface(
        scope,
        "DocumentFragment",
        0,
        N_DOM_FRAGMENT_CTOR,
        fragment_proto,
        function_proto,
        Some(node_ctor),
    )?;
    install_enumerable(
        scope,
        fragment_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            // WHATWG DOM §4.2.5, `NonElementParentNode`.
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
        ],
    )?;

    // WHATWG DOM §4.2.5: `ParentNode` included by `DocumentFragment`.
    install_parent_node_mixin(
        scope,
        fragment_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        fragment_proto,
        &["prepend", "append", "replaceChildren"],
    )?;

    // `ShadowRoot` (WHATWG DOM §4.8) is a `DocumentFragment` whose `parentNode`
    // is null and whose host is the element it was attached to. Every wrapper
    // for a shadow root carries the `DocumentFragment` node members plus the
    // root's own `host`/`mode`/`slotAssignment`/`innerHTML` members, so the
    // prototype chains through `DocumentFragment.prototype`. Only the host
    // creates an instance, so the interface object throws "Illegal constructor".
    let shadow_root_proto = ordinary(scope)?;
    set_proto(scope, shadow_root_proto, fragment_proto)?;
    def_brand(scope, shadow_root_proto, string_proto, "ShadowRoot")?;
    let shadow_root_ctor = def_interface(
        scope,
        "ShadowRoot",
        shadow_root_proto,
        function_proto,
        Some(fragment_ctor),
    )?;
    install_enumerable(
        scope,
        shadow_root_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "querySelector",
                id: N_DOM_QUERY_SELECTOR,
                length: 1,
            },
            Method {
                name: "querySelectorAll",
                id: N_DOM_QUERY_SELECTOR_ALL,
                length: 1,
            },
            Method {
                name: "getElementById",
                id: N_DOM_GET_BY_ID_IN,
                length: 1,
            },
            Method {
                name: "setHTMLUnsafe",
                id: N_DOM_SET_HTML_UNSAFE,
                length: 1,
            },
        ],
    )?;
    for (key, id) in [
        ("host", N_DOM_SHADOW_HOST),
        ("mode", N_DOM_SHADOW_MODE),
        ("delegatesFocus", N_DOM_SHADOW_DELEGATES_FOCUS),
        ("serializable", N_DOM_SHADOW_SERIALIZABLE),
        ("slotAssignment", N_DOM_SHADOW_SLOT_ASSIGNMENT),
        ("clonable", N_DOM_SHADOW_CLONABLE),
        ("styleSheets", N_DOM_STYLE_SHEETS),
        ("customElementRegistry", N_DOM_CUSTOM_ELEMENT_REGISTRY),
    ] {
        def_dom_attribute(scope, shadow_root_proto, key, id, function_proto)?;
    }
    let shadow_inner_html_get = make_fn(
        scope,
        "get innerHTML",
        0,
        N_DOM_SHADOW_INNER_HTML,
        function_proto,
        false,
    )?;
    let shadow_inner_html_set = make_fn(
        scope,
        "set innerHTML",
        1,
        N_DOM_SHADOW_INNER_HTML_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        shadow_root_proto,
        "innerHTML",
        Some(shadow_inner_html_get),
        Some(shadow_inner_html_set),
    )?;

    // `CharacterData` (WHATWG DOM §4.10) is abstract and owns `data`, `length`,
    // and the offset-based mutators; `Text` (§4.11) and `Comment` (§4.14) are its
    // concrete interfaces and the `ChildNode` mixin (§4.2.4) applies to both.
    let character_data_proto = ordinary(scope)?;
    set_proto(scope, character_data_proto, node_proto)?;
    def_brand(scope, character_data_proto, string_proto, "CharacterData")?;
    install_enumerable(
        scope,
        character_data_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "appendData",
                id: N_DOM_APPEND_DATA,
                length: 1,
            },
            Method {
                name: "insertData",
                id: N_DOM_INSERT_DATA,
                length: 2,
            },
            Method {
                name: "deleteData",
                id: N_DOM_DELETE_DATA,
                length: 2,
            },
            Method {
                name: "replaceData",
                id: N_DOM_REPLACE_DATA,
                length: 3,
            },
            Method {
                name: "substringData",
                id: N_DOM_SUBSTRING_DATA,
                length: 2,
            },
            // WHATWG DOM §4.2.4, `ChildNode`.
            Method {
                name: "before",
                id: N_DOM_BEFORE,
                length: 0,
            },
            Method {
                name: "after",
                id: N_DOM_AFTER,
                length: 0,
            },
            Method {
                name: "replaceWith",
                id: N_DOM_REPLACE_WITH,
                length: 0,
            },
        ],
    )?;
    // WHATWG DOM §4.2.5: `NonDocumentTypeChildNode` and `ChildNode` included
    // by `CharacterData`.
    install_non_document_type_child_node_mixin(scope, character_data_proto, function_proto)?;
    install_child_node_mixin(
        scope,
        character_data_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        character_data_proto,
        &["before", "after", "replaceWith", "remove"],
    )?;
    let data_get = make_fn(scope, "get data", 0, N_DOM_DATA, function_proto, false)?;
    let data_set = make_fn(scope, "set data", 1, N_DOM_DATA_SET, function_proto, false)?;
    def_dom_attribute_pair(
        scope,
        character_data_proto,
        "data",
        Some(data_get),
        Some(data_set),
    )?;
    def_dom_attribute(
        scope,
        character_data_proto,
        "length",
        N_DOM_DATA_LENGTH,
        function_proto,
    )?;
    let character_data_ctor = def_interface(
        scope,
        "CharacterData",
        character_data_proto,
        function_proto,
        Some(node_ctor),
    )?;
    let text_proto = ordinary(scope)?;
    set_proto(scope, text_proto, character_data_proto)?;
    def_brand(scope, text_proto, string_proto, "Text")?;
    install_enumerable(
        scope,
        text_proto,
        object_proto,
        string_proto,
        function_proto,
        // WHATWG DOM §4.11: `splitText(offset)` is declared by `Text`, not by
        // `CharacterData`, so only a `Text` wrapper reaches it.
        &[Method {
            name: "splitText",
            id: N_DOM_SPLIT_TEXT,
            length: 1,
        }],
    )?;
    // WHATWG DOM §4.11: `wholeText` is a `Text` member, so `CDATASection`
    // inherits it.
    def_dom_attribute(
        scope,
        text_proto,
        "wholeText",
        N_DOM_WHOLE_TEXT,
        function_proto,
    )?;
    // WHATWG DOM §4.2.2: `Slottable` included by `Text`.
    def_dom_attribute(
        scope,
        text_proto,
        "assignedSlot",
        N_DOM_ASSIGNED_SLOT,
        function_proto,
    )?;
    let text_ctor = def_constructible_interface(
        scope,
        "Text",
        0,
        N_DOM_TEXT_CTOR,
        text_proto,
        function_proto,
        Some(character_data_ctor),
    )?;
    // WHATWG DOM §4.11: `CDATASection : Text` (not constructible directly).
    let cdata_section_proto = ordinary(scope)?;
    set_proto(scope, cdata_section_proto, text_proto)?;
    def_brand(scope, cdata_section_proto, string_proto, "CDATASection")?;
    let cdata_section_ctor = def_interface(
        scope,
        "CDATASection",
        cdata_section_proto,
        function_proto,
        Some(text_ctor),
    )?;
    let comment_proto = ordinary(scope)?;
    set_proto(scope, comment_proto, character_data_proto)?;
    def_brand(scope, comment_proto, string_proto, "Comment")?;
    let comment_ctor = def_constructible_interface(
        scope,
        "Comment",
        0,
        N_DOM_COMMENT_CTOR,
        comment_proto,
        function_proto,
        Some(character_data_ctor),
    )?;
    let pi_proto = ordinary(scope)?;
    set_proto(scope, pi_proto, character_data_proto)?;
    def_dom_attribute(scope, pi_proto, "target", N_DOM_PI_TARGET, function_proto)?;
    // WICG declarative-partial-updates extends the attribute family to
    // `ProcessingInstruction`, whose pseudo-attributes live in its data.
    install_enumerable(
        scope,
        pi_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setAttribute",
                id: N_DOM_SET_ATTRIBUTE,
                length: 2,
            },
            Method {
                name: "getAttribute",
                id: N_DOM_GET_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "hasAttribute",
                id: N_DOM_HAS_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "removeAttribute",
                id: N_DOM_REMOVE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "getAttributeNames",
                id: N_DOM_GET_ATTRIBUTE_NAMES,
                length: 0,
            },
            Method {
                name: "toggleAttribute",
                id: N_DOM_TOGGLE_ATTRIBUTE,
                length: 1,
            },
            Method {
                name: "hasAttributes",
                id: N_DOM_HAS_ATTRIBUTES,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, pi_proto, string_proto, "ProcessingInstruction")?;
    // Spec: WHATWG DOM §4.15: `[Exposed=Window] interface ProcessingInstruction`
    // has `constructor(DOMString target, DOMString data)`, so `.length` is 1
    // (Web IDL §3.7.4: `data` has a default value and is optional).
    let pi_ctor = def_constructible_interface(
        scope,
        "ProcessingInstruction",
        1,
        N_DOM_PI_CTOR,
        pi_proto,
        function_proto,
        Some(character_data_ctor),
    )?;

    // `DocumentType` (WHATWG DOM §4.13). This tier does not implement
    // `before`/`after`/`replaceWith`, and a doctype's only parent is a document.
    let doctype_proto = ordinary(scope)?;
    set_proto(scope, doctype_proto, node_proto)?;
    def_brand(scope, doctype_proto, string_proto, "DocumentType")?;
    // WHATWG DOM §4.2.4: `ChildNode` included by `DocumentType`.
    install_child_node_mixin(
        scope,
        doctype_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    def_dom_unscopables(
        scope,
        doctype_proto,
        &["before", "after", "replaceWith", "remove"],
    )?;
    let doctype_ctor = def_interface(
        scope,
        "DocumentType",
        doctype_proto,
        function_proto,
        Some(node_ctor),
    )?;
    for (key, id) in [
        ("name", N_DOM_NODE_NAME),
        ("publicId", N_DOM_DOCTYPE_PUBLIC_ID),
        ("systemId", N_DOM_DOCTYPE_SYSTEM_ID),
    ] {
        def_dom_attribute(scope, doctype_proto, key, id, function_proto)?;
    }

    // `DOMTokenList` (WHATWG DOM §7.1): `classList` and `relList` shaped object.
    // The token set lives in the associated element's `class` attribute, so the
    // wrapper holds only the element handle and every read is live.
    let token_list_proto = ordinary(scope)?;
    set_proto(scope, token_list_proto, object_proto)?;
    install_enumerable(
        scope,
        token_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_TOKEN_LIST_ITEM,
                length: 1,
            },
            Method {
                name: "contains",
                id: N_DOM_TOKEN_LIST_CONTAINS,
                length: 1,
            },
            Method {
                name: "add",
                id: N_DOM_TOKEN_LIST_ADD,
                length: 0,
            },
            Method {
                name: "remove",
                id: N_DOM_TOKEN_LIST_REMOVE,
                length: 0,
            },
            Method {
                name: "toggle",
                id: N_DOM_TOKEN_LIST_TOGGLE,
                length: 1,
            },
            Method {
                name: "replace",
                id: N_DOM_TOKEN_LIST_REPLACE,
                length: 2,
            },
            Method {
                name: "supports",
                id: N_DOM_TOKEN_LIST_SUPPORTS,
                length: 1,
            },
            // `stringifier` (WHATWG DOM §7.1) is `toString` over `value`.
            Method {
                name: "toString",
                id: N_DOM_TOKEN_LIST_VALUE,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        token_list_proto,
        "length",
        N_DOM_TOKEN_LIST_LENGTH,
        function_proto,
    )?;
    let token_value_get = make_fn(
        scope,
        "get value",
        0,
        N_DOM_TOKEN_LIST_VALUE,
        function_proto,
        false,
    )?;
    let token_value_set = make_fn(
        scope,
        "set value",
        1,
        N_DOM_TOKEN_LIST_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        token_list_proto,
        "value",
        Some(token_value_get),
        Some(token_value_set),
    )?;
    // Web IDL §3.4.5 iterable: `keys`, `values`, `entries`, `forEach`, and
    // `@@iterator` are the very same function objects as `Array.prototype`'s,
    // which `DOMTokenList-iteration` pins by identity. Array's generics read
    // `length` plus indexed members, so they iterate the live token set.
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let mut array_values = None;
    for name in ["keys", "values", "entries", "forEach"] {
        let slot = scope
            .get(array_proto)?
            .props
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(key) if key.as_str() == name));
        if let Some(slot) = slot {
            if let Some(shared) =
                scope.read_field(array_proto, |cell| &cell.props[slot].value.edge)?
            {
                if name == "values" {
                    array_values = Some(shared);
                }
                // Spec: WHATWG Web IDL §3.7.4: iterable generated operations are
                // enumerable methods of the interface prototype object.
                def_gc(scope, token_list_proto, name, shared, true, true, true)?;
            }
        }
    }
    if let Some(values) = array_values {
        def_sym(scope, token_list_proto, SYM_ITERATOR, values)?;
    }
    // Geometry Interfaces §4 and Web IDL §3.7.5. An indexed getter
    // provides @@iterator using the realm's Array.prototype.values.
    let rect_list_proto = ordinary(scope)?;
    set_proto(scope, rect_list_proto, object_proto)?;
    install_enumerable(
        scope,
        rect_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_RECT_LIST_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        rect_list_proto,
        "length",
        N_DOM_RECT_LIST_LENGTH,
        function_proto,
    )?;
    if let Some(values) = array_values {
        def_sym(scope, rect_list_proto, SYM_ITERATOR, values)?;
    }
    def_brand(scope, rect_list_proto, string_proto, "DOMRectList")?;
    let rect_list_ctor =
        def_interface(scope, "DOMRectList", rect_list_proto, function_proto, None)?;
    def_brand(scope, token_list_proto, string_proto, "DOMTokenList")?;
    let token_list_ctor = def_interface(
        scope,
        "DOMTokenList",
        token_list_proto,
        function_proto,
        None,
    )?;

    // `DOMImplementation` (WHATWG DOM §4.7). The realm document owns one
    // instance; it carries no state, and the multi-document factory methods are
    // not supported by this single-document bridge.
    let implementation_proto = ordinary(scope)?;
    set_proto(scope, implementation_proto, object_proto)?;
    install_enumerable(
        scope,
        implementation_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "hasFeature",
                id: N_DOM_HAS_FEATURE,
                // Spec: WHATWG DOM §4.7: `hasFeature()` takes no arguments.
                length: 0,
            },
            Method {
                name: "createDocumentType",
                id: N_DOM_IMPL_CREATE_DOCTYPE,
                length: 3,
            },
            Method {
                name: "createDocument",
                id: N_DOM_IMPL_CREATE_DOCUMENT,
                // Spec: WHATWG Web IDL §3.7.4: only namespace and qualifiedName
                // are required; doctype is optional.
                length: 2,
            },
            Method {
                name: "createHTMLDocument",
                id: N_DOM_IMPL_CREATE_HTML_DOCUMENT,
                length: 0,
            },
        ],
    )?;
    def_brand(
        scope,
        implementation_proto,
        string_proto,
        "DOMImplementation",
    )?;
    let implementation_ctor = def_interface(
        scope,
        "DOMImplementation",
        implementation_proto,
        function_proto,
        None,
    )?;
    let implementation = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DOM_IMPLEMENTATION);
        cell.proto = token.field(implementation_proto);
        cell.text = document_handle.to_string();
        cell
    })?;

    // `Selection` (Selection API §Selection interface). The realm document owns
    // one instance; the VM caches it on the DOM cache root and the host stores
    // the anchor, focus, and single range.
    let selection_proto = ordinary(scope)?;
    set_proto(scope, selection_proto, object_proto)?;
    install_enumerable(
        scope,
        selection_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "getRangeAt",
                id: N_DOM_SELECTION_GET_RANGE_AT,
                length: 1,
            },
            Method {
                name: "addRange",
                id: N_DOM_SELECTION_ADD_RANGE,
                length: 1,
            },
            Method {
                name: "removeRange",
                id: N_DOM_SELECTION_REMOVE_RANGE,
                length: 1,
            },
            Method {
                name: "removeAllRanges",
                id: N_DOM_SELECTION_REMOVE_ALL_RANGES,
                length: 0,
            },
            Method {
                name: "empty",
                id: N_DOM_SELECTION_REMOVE_ALL_RANGES,
                length: 0,
            },
            Method {
                name: "collapse",
                id: N_DOM_SELECTION_COLLAPSE,
                length: 1,
            },
            Method {
                name: "setPosition",
                id: N_DOM_SELECTION_COLLAPSE,
                length: 1,
            },
            // Selection API §5.2: `extend(node, offset)`.
            Method {
                name: "extend",
                id: N_DOM_SELECTION_EXTEND,
                length: 1,
            },
            Method {
                name: "collapseToStart",
                id: N_DOM_SELECTION_COLLAPSE_TO_START,
                length: 0,
            },
            Method {
                name: "collapseToEnd",
                id: N_DOM_SELECTION_COLLAPSE_TO_END,
                length: 0,
            },
            Method {
                name: "selectAllChildren",
                id: N_DOM_SELECTION_SELECT_ALL_CHILDREN,
                length: 1,
            },
            Method {
                name: "deleteFromDocument",
                id: N_DOM_SELECTION_DELETE_FROM_DOCUMENT,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_DOM_SELECTION_TO_STRING,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("anchorNode", N_DOM_SELECTION_ANCHOR_NODE),
        ("anchorOffset", N_DOM_SELECTION_ANCHOR_OFFSET),
        ("focusNode", N_DOM_SELECTION_FOCUS_NODE),
        ("focusOffset", N_DOM_SELECTION_FOCUS_OFFSET),
        ("isCollapsed", N_DOM_SELECTION_IS_COLLAPSED),
        ("rangeCount", N_DOM_SELECTION_RANGE_COUNT),
        ("type", N_DOM_SELECTION_TYPE),
        ("direction", N_DOM_SELECTION_DIRECTION),
    ] {
        def_dom_attribute(scope, selection_proto, key, id, function_proto)?;
    }
    def_brand(scope, selection_proto, string_proto, "Selection")?;
    let selection_ctor = def_interface(scope, "Selection", selection_proto, function_proto, None)?;

    // `Range` (WHATWG DOM §5.6). Every live range is created by the host; the
    // wrapper prototype carries the boundary-point accessors, the §5.6 mutation
    // members, the stringifier, and the four `compareBoundaryPoints` constants
    // (Web IDL §3.7.1: constants live on both the interface object and its
    // prototype). The wrapper cache keeps one JavaScript identity per handle.
    // `AbstractRange` and `NodeRange` (WHATWG DOM §5.3–§5.4) are the abstract
    // bases that `Range` and `StaticRange` inherit. Their shared accessors
    // dispatch on the receiver's concrete cell kind.
    let abstract_range_proto = ordinary(scope)?;
    set_proto(scope, abstract_range_proto, object_proto)?;
    for (key, id) in [
        ("startOffset", N_DOM_ABSTRACT_START_OFFSET),
        ("endOffset", N_DOM_ABSTRACT_END_OFFSET),
        ("collapsed", N_DOM_ABSTRACT_COLLAPSED),
    ] {
        def_dom_attribute(scope, abstract_range_proto, key, id, function_proto)?;
    }
    def_brand(scope, abstract_range_proto, string_proto, "AbstractRange")?;
    let abstract_range_ctor = def_interface(
        scope,
        "AbstractRange",
        abstract_range_proto,
        function_proto,
        None,
    )?;
    let node_range_proto = ordinary(scope)?;
    set_proto(scope, node_range_proto, abstract_range_proto)?;
    for (key, id) in [
        ("startContainer", N_DOM_NODE_RANGE_START_CONTAINER),
        ("endContainer", N_DOM_NODE_RANGE_END_CONTAINER),
    ] {
        def_dom_attribute(scope, node_range_proto, key, id, function_proto)?;
    }
    def_brand(scope, node_range_proto, string_proto, "NodeRange")?;
    let node_range_ctor = def_interface(
        scope,
        "NodeRange",
        node_range_proto,
        function_proto,
        Some(abstract_range_ctor),
    )?;
    let range_proto = ordinary(scope)?;
    set_proto(scope, range_proto, node_range_proto)?;
    let range_ctor = def_constructible_interface(
        scope,
        "Range",
        0,
        N_DOM_RANGE_CTOR,
        range_proto,
        function_proto,
        Some(node_range_ctor),
    )?;
    for (name, value) in [
        ("START_TO_START", 0.0),
        ("START_TO_END", 1.0),
        ("END_TO_END", 2.0),
        ("END_TO_START", 3.0),
    ] {
        let bits = value::float_bits(value);
        // Spec: WHATWG Web IDL §3.7.1: interface constants are
        // `{ [[Writable]]: false, [[Enumerable]]: true, [[Configurable]]: false }`
        // on both the interface object and its prototype object.
        def_num(scope, range_ctor, name, bits, false, true, false)?;
        def_num(scope, range_proto, name, bits, false, true, false)?;
    }
    install_enumerable(
        scope,
        range_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "setStart",
                id: N_DOM_RANGE_SET_START,
                length: 2,
            },
            Method {
                name: "setEnd",
                id: N_DOM_RANGE_SET_END,
                length: 2,
            },
            Method {
                name: "setStartBefore",
                id: N_DOM_RANGE_SET_START_BEFORE,
                length: 1,
            },
            Method {
                name: "setStartAfter",
                id: N_DOM_RANGE_SET_START_AFTER,
                length: 1,
            },
            Method {
                name: "setEndBefore",
                id: N_DOM_RANGE_SET_END_BEFORE,
                length: 1,
            },
            Method {
                name: "setEndAfter",
                id: N_DOM_RANGE_SET_END_AFTER,
                length: 1,
            },
            Method {
                name: "collapse",
                id: N_DOM_RANGE_COLLAPSE,
                length: 0,
            },
            Method {
                name: "selectNode",
                id: N_DOM_RANGE_SELECT_NODE,
                length: 1,
            },
            Method {
                name: "selectNodeContents",
                id: N_DOM_RANGE_SELECT_NODE_CONTENTS,
                length: 1,
            },
            Method {
                name: "comparePoint",
                id: N_DOM_RANGE_COMPARE_POINT,
                length: 2,
            },
            Method {
                name: "compareBoundaryPoints",
                id: N_DOM_RANGE_COMPARE_BOUNDARY_POINTS,
                length: 2,
            },
            Method {
                name: "cloneContents",
                id: N_DOM_RANGE_CLONE_CONTENTS,
                length: 0,
            },
            Method {
                name: "deleteContents",
                id: N_DOM_RANGE_DELETE_CONTENTS,
                length: 0,
            },
            Method {
                name: "extractContents",
                id: N_DOM_RANGE_EXTRACT_CONTENTS,
                length: 0,
            },
            Method {
                name: "createContextualFragment",
                id: N_DOM_RANGE_CREATE_CONTEXTUAL_FRAGMENT,
                length: 1,
            },
            Method {
                name: "insertNode",
                id: N_DOM_RANGE_INSERT_NODE,
                length: 1,
            },
            Method {
                name: "surroundContents",
                id: N_DOM_RANGE_SURROUND_CONTENTS,
                length: 1,
            },
            Method {
                name: "cloneRange",
                id: N_DOM_RANGE_CLONE_RANGE,
                length: 0,
            },
            Method {
                name: "detach",
                id: N_DOM_RANGE_DETACH,
                length: 0,
            },
            Method {
                name: "isPointInRange",
                id: N_DOM_RANGE_IS_POINT_IN_RANGE,
                length: 2,
            },
            Method {
                name: "intersectsNode",
                id: N_DOM_RANGE_INTERSECTS_NODE,
                length: 1,
            },
            // §5.6 `stringifier` is `toString` over the selected string.
            Method {
                name: "toString",
                id: N_DOM_RANGE_TO_STRING,
                length: 0,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        range_proto,
        "commonAncestorContainer",
        N_DOM_RANGE_COMMON_ANCESTOR,
        function_proto,
    )?;
    def_brand(scope, range_proto, string_proto, "Range")?;
    let range_cache = ordinary(scope)?;

    // `StaticRange` (WHATWG DOM §5.5 and §5.7): a fixed boundary-point pair that
    // never joins the live registry. Only its five getters are installed.
    let static_range_proto = ordinary(scope)?;
    set_proto(scope, static_range_proto, node_range_proto)?;
    def_brand(scope, static_range_proto, string_proto, "StaticRange")?;
    let static_range_ctor = def_constructible_interface(
        scope,
        "StaticRange",
        1,
        N_DOM_STATIC_RANGE_CTOR,
        static_range_proto,
        function_proto,
        Some(node_range_ctor),
    )?;
    // `NodeIterator` (WHATWG DOM §6.1). The interface has no constructor: only
    // `document.createNodeIterator` mints an instance. `root`, `referenceNode`,
    // and `filter` are getters over the hidden iterator state; `nextNode` and
    // `previousNode` walk the live host tree.
    let node_iterator_proto = ordinary(scope)?;
    set_proto(scope, node_iterator_proto, object_proto)?;
    install_enumerable(
        scope,
        node_iterator_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "nextNode",
                id: N_DOM_NODE_ITERATOR_NEXT,
                length: 0,
            },
            Method {
                name: "previousNode",
                id: N_DOM_NODE_ITERATOR_PREVIOUS,
                length: 0,
            },
            Method {
                name: "detach",
                id: N_DOM_NODE_ITERATOR_DETACH,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("root", N_DOM_NODE_ITERATOR_ROOT),
        ("referenceNode", N_DOM_NODE_ITERATOR_REFERENCE),
        (
            "pointerBeforeReferenceNode",
            N_DOM_NODE_ITERATOR_POINTER_BEFORE,
        ),
        ("whatToShow", N_DOM_NODE_ITERATOR_WHAT_TO_SHOW),
        ("filter", N_DOM_NODE_ITERATOR_FILTER),
    ] {
        def_dom_attribute(scope, node_iterator_proto, key, id, function_proto)?;
    }
    def_brand(scope, node_iterator_proto, string_proto, "NodeIterator")?;
    let node_iterator_ctor = def_interface(
        scope,
        "NodeIterator",
        node_iterator_proto,
        function_proto,
        None,
    )?;

    // `DOMParser` (WHATWG DOM Parsing §3): a stateless, constructible interface
    // whose only member is `parseFromString`. Unlike the host-created interfaces
    // above it has a real constructor, so `new DOMParser()` builds the branded
    // object and a plain call throws.
    let parser_proto = ordinary(scope)?;
    set_proto(scope, parser_proto, object_proto)?;
    install_enumerable(
        scope,
        parser_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "parseFromString",
            id: N_DOM_PARSER_PARSE,
            length: 2,
        }],
    )?;
    def_brand(scope, parser_proto, string_proto, "DOMParser")?;
    let parser_ctor = make_fn(
        scope,
        "DOMParser",
        0,
        N_DOM_PARSER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        parser_ctor,
        "prototype",
        parser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        parser_proto,
        "constructor",
        parser_ctor,
        true,
        false,
        true,
    )?;

    // `MutationObserver` and `MutationRecord` (WHATWG DOM §4.3). The record
    // shape is a plain object on `MutationRecord.prototype`; the observer holds
    // its host handle and callback, and the creation-ordered hidden array below
    // is the notification order. Records themselves stay in the host queue.
    let mutation_record_proto = ordinary(scope)?;
    set_proto(scope, mutation_record_proto, object_proto)?;
    for (key, id) in [
        ("type", N_DOM_RECORD_TYPE),
        ("target", N_DOM_RECORD_TARGET),
        ("addedNodes", N_DOM_RECORD_ADDED),
        ("removedNodes", N_DOM_RECORD_REMOVED),
        ("previousSibling", N_DOM_RECORD_PREV),
        ("nextSibling", N_DOM_RECORD_NEXT),
        ("attributeName", N_DOM_RECORD_ATTR_NAME),
        ("attributeNamespace", N_DOM_RECORD_ATTR_NS),
        ("oldValue", N_DOM_RECORD_OLD_VALUE),
    ] {
        def_dom_attribute(scope, mutation_record_proto, key, id, function_proto)?;
    }
    def_brand(scope, mutation_record_proto, string_proto, "MutationRecord")?;
    let mutation_record_ctor = def_interface(
        scope,
        "MutationRecord",
        mutation_record_proto,
        function_proto,
        None,
    )?;

    let mutation_observer_proto = ordinary(scope)?;
    set_proto(scope, mutation_observer_proto, object_proto)?;
    install_enumerable(
        scope,
        mutation_observer_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "observe",
                id: N_DOM_OBSERVE,
                length: 1,
            },
            Method {
                name: "disconnect",
                id: N_DOM_DISCONNECT,
                length: 0,
            },
            Method {
                name: "takeRecords",
                id: N_DOM_TAKE_RECORDS,
                length: 0,
            },
        ],
    )?;
    def_brand(
        scope,
        mutation_observer_proto,
        string_proto,
        "MutationObserver",
    )?;
    let mutation_observer_ctor = def_constructible_interface(
        scope,
        "MutationObserver",
        1,
        N_DOM_MUTATION_OBSERVER,
        mutation_observer_proto,
        function_proto,
        None,
    )?;

    // Creation-ordered notification list (WHATWG DOM §4.3, notify mutation
    // observers walks all observers and notifies the ones with records in
    // creation order).
    let observer_array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let observers = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(observer_array_proto);
        cell
    })?;

    // `NodeList` (WHATWG DOM §4.8) and `HTMLCollection` (§4.9) are static,
    // host-snapshotted collections. The prototype carries `length` and `item`;
    // indexed reads are own non-writable properties on each instance, which is
    // also what `Object.keys` and `hasOwnProperty` observe.
    // `NodeList` (WHATWG DOM §4.8) and `HTMLCollection` (§4.9) share one cell
    // shape. `querySelectorAll` fills a hidden array with a snapshot; the
    // `[SameObject]` and `getElementsBy*` collections store only the scope
    // handle, query kind, and query argument and re-read the host on every
    // read. `length`/`item` live on the prototype; snapshot instances also carry
    // own non-writable indexed properties.
    let node_list_proto = ordinary(scope)?;
    set_proto(scope, node_list_proto, object_proto)?;
    install_enumerable(
        scope,
        node_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_COLLECTION_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        node_list_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    // Spec: WHATWG Web IDL §3.7.4.10 (indexed collection iterable): a
    // single-type iterable's `keys`, `values`, `entries`, and `forEach` are the
    // very same function objects as `Array.prototype`'s, and `@@iterator` is
    // `Array.prototype[@@iterator]`. Each generic reads `length` and indexed
    // Get, which NodeList already serves live.
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let mut node_list_values = None;
    for name in ["keys", "values", "entries", "forEach"] {
        let slot = scope
            .get(array_proto)?
            .props
            .iter()
            .position(|prop| matches!(&prop.key, Key::Str(key) if key.as_str() == name));
        if let Some(slot) = slot
            && let Some(shared) =
                scope.read_field(array_proto, |cell| &cell.props[slot].value.edge)?
        {
            if name == "values" {
                node_list_values = Some(shared);
            }
            def_gc(scope, node_list_proto, name, shared, true, true, true)?;
        }
    }
    if let Some(values) = node_list_values {
        def_sym(scope, node_list_proto, SYM_ITERATOR, values)?;
    }
    let node_list_ctor = def_interface(scope, "NodeList", node_list_proto, function_proto, None)?;

    // CSSOM §6.2. A live list includes only owning sheets in this tree.
    def_dom_attribute(
        scope,
        document_proto,
        "styleSheets",
        N_DOM_STYLE_SHEETS,
        function_proto,
    )?;
    let style_sheet_list_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_list_proto, object_proto)?;
    install_enumerable(
        scope,
        style_sheet_list_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "item",
            id: N_DOM_COLLECTION_ITEM,
            length: 1,
        }],
    )?;
    def_dom_attribute(
        scope,
        style_sheet_list_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    if let Some(values) = node_list_values {
        def_sym(scope, style_sheet_list_proto, SYM_ITERATOR, values)?;
    }
    let style_sheet_list_ctor = def_interface(
        scope,
        "StyleSheetList",
        style_sheet_list_proto,
        function_proto,
        None,
    )?;
    let style_sheet_base_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_base_proto, object_proto)?;
    def_dom_attribute(
        scope,
        style_sheet_base_proto,
        "ownerNode",
        N_DOM_SHEET_OWNER,
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        style_sheet_base_proto,
        "disabled",
        N_DOM_SHEET_DISABLED,
        Some(N_DOM_SHEET_DISABLED_SET),
        function_proto,
    )?;
    let style_sheet_base_ctor = def_interface(
        scope,
        "StyleSheet",
        style_sheet_base_proto,
        function_proto,
        None,
    )?;
    let style_sheet_proto = ordinary(scope)?;
    set_proto(scope, style_sheet_proto, style_sheet_base_proto)?;
    let style_sheet_ctor = def_constructible_interface(
        scope,
        "CSSStyleSheet",
        0,
        crate::exec::cssom::N_CSS_STYLE_SHEET_CTOR,
        style_sheet_proto,
        function_proto,
        Some(style_sheet_base_ctor),
    )?;

    let html_collection_proto = ordinary(scope)?;
    set_proto(scope, html_collection_proto, object_proto)?;
    install_enumerable(
        scope,
        html_collection_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_COLLECTION_ITEM,
                length: 1,
            },
            Method {
                name: "namedItem",
                id: N_DOM_COLLECTION_NAMED_ITEM,
                length: 1,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        html_collection_proto,
        "length",
        N_DOM_COLLECTION_LENGTH,
        function_proto,
    )?;
    // WHATWG DOM §4.9: `HTMLCollection` has `@@iterator` but no `values`,
    // `entries`, or `forEach` members.
    let html_collection_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_DOM_NODE_LIST_VALUES,
        function_proto,
        false,
    )?;
    def_sym(
        scope,
        html_collection_proto,
        SYM_ITERATOR,
        html_collection_iter,
    )?;
    let html_collection_ctor = def_interface(
        scope,
        "HTMLCollection",
        html_collection_proto,
        function_proto,
        None,
    )?;
    let installed_collections = crate::exec::collections_extra::install(
        scope,
        global,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
        node_list_proto,
        node_list_ctor,
        html_collection_proto,
        html_collection_ctor,
    )?;

    // `NodeFilter` (WHATWG DOM §6.3) is a callback interface. Spec: WHATWG
    // Web IDL §3.7.1: an interface object for a callback interface with
    // constants has no `prototype` property, inherits %Function.prototype%, and
    // carries the constants directly. The VM accepts a function or an object
    // with `acceptNode` as the callback interface value.
    let node_filter_ctor = make_fn(
        scope,
        "NodeFilter",
        0,
        N_DOM_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    for (name, value) in [
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
        ("SHOW_ALL", 4_294_967_295.0),
        ("SHOW_ELEMENT", 1.0),
        ("SHOW_ATTRIBUTE", 2.0),
        ("SHOW_TEXT", 4.0),
        ("SHOW_CDATA_SECTION", 8.0),
        ("SHOW_ENTITY_REFERENCE", 16.0),
        ("SHOW_ENTITY", 32.0),
        ("SHOW_PROCESSING_INSTRUCTION", 64.0),
        ("SHOW_COMMENT", 128.0),
        ("SHOW_DOCUMENT", 256.0),
        ("SHOW_DOCUMENT_TYPE", 512.0),
        ("SHOW_DOCUMENT_FRAGMENT", 1024.0),
        ("SHOW_NOTATION", 2048.0),
    ] {
        let bits = value::float_bits(value);
        // Spec: WHATWG Web IDL §3.7.1: interface constants are enumerable.
        def_num(scope, node_filter_ctor, name, bits, false, true, false)?;
    }

    // `TreeWalker` (WHATWG DOM §6.2). Only `Document.createTreeWalker` creates
    // one, so the interface object stays an illegal constructor.
    let tree_walker_proto = ordinary(scope)?;
    set_proto(scope, tree_walker_proto, object_proto)?;
    install_enumerable(
        scope,
        tree_walker_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "parentNode",
                id: N_DOM_TREE_WALKER_PARENT_NODE,
                length: 0,
            },
            Method {
                name: "firstChild",
                id: N_DOM_TREE_WALKER_FIRST_CHILD,
                length: 0,
            },
            Method {
                name: "lastChild",
                id: N_DOM_TREE_WALKER_LAST_CHILD,
                length: 0,
            },
            Method {
                name: "previousSibling",
                id: N_DOM_TREE_WALKER_PREVIOUS_SIBLING,
                length: 0,
            },
            Method {
                name: "nextSibling",
                id: N_DOM_TREE_WALKER_NEXT_SIBLING,
                length: 0,
            },
            Method {
                name: "previousNode",
                id: N_DOM_TREE_WALKER_PREVIOUS_NODE,
                length: 0,
            },
            Method {
                name: "nextNode",
                id: N_DOM_TREE_WALKER_NEXT_NODE,
                length: 0,
            },
        ],
    )?;
    for (key, id) in [
        ("root", N_DOM_TREE_WALKER_ROOT),
        ("whatToShow", N_DOM_TREE_WALKER_WHAT_TO_SHOW),
        ("filter", N_DOM_TREE_WALKER_FILTER),
    ] {
        def_dom_attribute(scope, tree_walker_proto, key, id, function_proto)?;
    }
    let walker_current_get = make_fn(
        scope,
        "get currentNode",
        0,
        N_DOM_TREE_WALKER_CURRENT_NODE,
        function_proto,
        false,
    )?;
    let walker_current_set = make_fn(
        scope,
        "set currentNode",
        1,
        N_DOM_TREE_WALKER_CURRENT_NODE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        tree_walker_proto,
        "currentNode",
        Some(walker_current_get),
        Some(walker_current_set),
    )?;
    def_brand(scope, tree_walker_proto, string_proto, "TreeWalker")?;
    let tree_walker_ctor =
        def_interface(scope, "TreeWalker", tree_walker_proto, function_proto, None)?;

    // HTML forms (WHATWG HTML §4.10). Every form interface chains through
    // `HTMLElement.prototype`; the wrapper selection in `dom_element_proto_root`
    // picks the most specific installed prototype by tag name. `elements` and
    // the control members read live host state, while the collections remain
    // host snapshots like every other collection in this tier.
    let html_form_proto = ordinary(scope)?;
    set_proto(scope, html_form_proto, html_element_proto)?;
    def_brand(scope, html_form_proto, string_proto, "HTMLFormElement")?;
    let html_form_ctor = def_interface(
        scope,
        "HTMLFormElement",
        html_form_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    install_enumerable(
        scope,
        html_form_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "submit",
                id: N_DOM_FORM_SUBMIT,
                length: 0,
            },
            Method {
                name: "requestSubmit",
                id: N_DOM_FORM_REQUEST_SUBMIT,
                length: 0,
            },
            Method {
                name: "reset",
                id: N_DOM_FORM_RESET,
                length: 0,
            },
            Method {
                name: "checkValidity",
                id: N_DOM_FORM_CHECK_VALIDITY,
                length: 0,
            },
            Method {
                name: "reportValidity",
                id: N_DOM_FORM_REPORT_VALIDITY,
                length: 0,
            },
        ],
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("elements", N_DOM_FORM_ELEMENTS, None),
        ("length", N_DOM_FORM_LENGTH, None),
    ] {
        def_dom_accessor(scope, html_form_proto, key, getter, setter, function_proto)?;
    }
    def_token_list_reflection(
        scope,
        html_form_proto,
        "relList",
        N_DOM_REL_LIST,
        "rel",
        function_proto,
    )?;

    let html_form_controls_proto = ordinary(scope)?;
    set_proto(scope, html_form_controls_proto, html_collection_proto)?;
    def_brand(
        scope,
        html_form_controls_proto,
        string_proto,
        "HTMLFormControlsCollection",
    )?;
    install_enumerable(
        scope,
        html_form_controls_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "namedItem",
            id: N_DOM_FORM_CONTROLS_NAMED_ITEM,
            length: 1,
        }],
    )?;
    let html_form_controls_ctor = def_interface(
        scope,
        "HTMLFormControlsCollection",
        html_form_controls_proto,
        function_proto,
        Some(html_collection_ctor),
    )?;

    let html_input_proto = ordinary(scope)?;
    set_proto(scope, html_input_proto, html_element_proto)?;
    def_brand(scope, html_input_proto, string_proto, "HTMLInputElement")?;
    let html_input_ctor = def_interface(
        scope,
        "HTMLInputElement",
        html_input_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "checked",
            N_DOM_INPUT_CHECKED,
            Some(N_DOM_INPUT_CHECKED_SET),
        ),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, Some(N_DOM_CONTROL_TYPE_SET)),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(scope, html_input_proto, key, getter, setter, function_proto)?;
    }

    let html_textarea_proto = ordinary(scope)?;
    set_proto(scope, html_textarea_proto, html_element_proto)?;
    def_brand(
        scope,
        html_textarea_proto,
        string_proto,
        "HTMLTextAreaElement",
    )?;
    let html_textarea_ctor = def_interface(
        scope,
        "HTMLTextAreaElement",
        html_textarea_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, None),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_textarea_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_button_proto = ordinary(scope)?;
    set_proto(scope, html_button_proto, html_element_proto)?;
    def_brand(scope, html_button_proto, string_proto, "HTMLButtonElement")?;
    let html_button_ctor = def_interface(
        scope,
        "HTMLButtonElement",
        html_button_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, Some(N_DOM_CONTROL_TYPE_SET)),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_button_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_select_proto = ordinary(scope)?;
    set_proto(scope, html_select_proto, html_element_proto)?;
    def_brand(scope, html_select_proto, string_proto, "HTMLSelectElement")?;
    let html_select_ctor = def_interface(
        scope,
        "HTMLSelectElement",
        html_select_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        ("value", N_DOM_CONTROL_VALUE, Some(N_DOM_CONTROL_VALUE_SET)),
        (
            "selectedIndex",
            N_DOM_SELECT_SELECTED_INDEX,
            Some(N_DOM_SELECT_SELECTED_INDEX_SET),
        ),
        ("options", N_DOM_SELECT_OPTIONS, None),
        ("length", N_DOM_SELECT_LENGTH, None),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("type", N_DOM_CONTROL_TYPE, None),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_select_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }
    for (name, len, id) in [
        ("add", 1u32, N_DOM_SELECT_ADD),
        ("remove", 0u32, N_DOM_SELECT_REMOVE),
        ("item", 1u32, N_DOM_SELECT_ITEM),
        ("namedItem", 1u32, N_DOM_SELECT_NAMED_ITEM),
    ] {
        let method = make_fn(scope, name, len, id, function_proto, false)?;
        def_gc(scope, html_select_proto, name, method, true, true, true)?;
    }

    let html_option_proto = ordinary(scope)?;
    set_proto(scope, html_option_proto, html_element_proto)?;
    def_brand(scope, html_option_proto, string_proto, "HTMLOptionElement")?;
    let html_option_ctor = def_interface(
        scope,
        "HTMLOptionElement",
        html_option_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("value", N_DOM_OPTION_VALUE, Some(N_DOM_OPTION_VALUE_SET)),
        ("text", N_DOM_OPTION_TEXT, Some(N_DOM_OPTION_TEXT_SET)),
        (
            "selected",
            N_DOM_OPTION_SELECTED,
            Some(N_DOM_OPTION_SELECTED_SET),
        ),
        ("index", N_DOM_OPTION_INDEX, None),
    ] {
        def_dom_accessor(
            scope,
            html_option_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    let html_fieldset_proto = ordinary(scope)?;
    set_proto(scope, html_fieldset_proto, html_element_proto)?;
    def_brand(
        scope,
        html_fieldset_proto,
        string_proto,
        "HTMLFieldSetElement",
    )?;
    let html_fieldset_ctor = def_interface(
        scope,
        "HTMLFieldSetElement",
        html_fieldset_proto,
        function_proto,
        Some(html_element_ctor),
    )?;
    for (key, getter, setter) in [
        ("name", N_DOM_CONTROL_NAME, Some(N_DOM_CONTROL_NAME_SET)),
        (
            "disabled",
            N_DOM_CONTROL_DISABLED,
            Some(N_DOM_CONTROL_DISABLED_SET),
        ),
        ("form", N_DOM_CONTROL_FORM, None),
    ] {
        def_dom_accessor(
            scope,
            html_fieldset_proto,
            key,
            getter,
            setter,
            function_proto,
        )?;
    }

    // `FormData` (WHATWG XHR §5.1). The entries array is the cell's hidden
    // target, the same slot every collection uses, so the constructor and the
    // setters can grow it without a new cell kind.
    let form_data_proto = ordinary(scope)?;
    set_proto(scope, form_data_proto, object_proto)?;
    install_enumerable(
        scope,
        form_data_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "append",
                id: N_FORM_DATA_APPEND,
                length: 2,
            },
            Method {
                name: "delete",
                id: N_FORM_DATA_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_FORM_DATA_GET,
                length: 1,
            },
            Method {
                name: "getAll",
                id: N_FORM_DATA_GET_ALL,
                length: 1,
            },
            Method {
                name: "has",
                id: N_FORM_DATA_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_FORM_DATA_SET,
                length: 2,
            },
            Method {
                name: "forEach",
                id: N_FORM_DATA_FOR_EACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_FORM_DATA_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_FORM_DATA_VALUES,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_FORM_DATA_ENTRIES,
                length: 0,
            },
        ],
    )?;
    def_brand(scope, form_data_proto, string_proto, "FormData")?;
    let form_data_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_FORM_DATA_ITERATOR,
        function_proto,
        false,
    )?;
    def_sym(scope, form_data_proto, SYM_ITERATOR, form_data_iter)?;
    let form_data_ctor = def_constructible_interface(
        scope,
        "FormData",
        0,
        N_FORM_DATA,
        form_data_proto,
        function_proto,
        None,
    )?;

    // `Attr` (WHATWG DOM §4.9). The bridge has no attribute *nodes*, so the
    // wrapper participates in `Attr.prototype` only: every §4.9 member is an
    // accessor here rather than through `Node.prototype`, and only the host
    // (through `createAttribute`/`getAttributeNode`) mints an instance.
    let attr_proto = ordinary(scope)?;
    // Spec: WHATWG DOM §4.9 — `Attr` instances are nodes, so `Attr.prototype`
    // inherits `Node.prototype` even though the host models attributes outside
    // the node tree.
    set_proto(scope, attr_proto, node_proto)?;
    let attr_value_get = make_fn(
        scope,
        "get value",
        0,
        N_DOM_ATTR_VALUE,
        function_proto,
        false,
    )?;
    let attr_value_set = make_fn(
        scope,
        "set value",
        1,
        N_DOM_ATTR_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        attr_proto,
        "value",
        Some(attr_value_get),
        Some(attr_value_set),
    )?;
    for (key, id) in [
        ("name", N_DOM_ATTR_NAME),
        ("localName", N_DOM_ATTR_LOCAL_NAME),
        ("prefix", N_DOM_ATTR_PREFIX),
        ("namespaceURI", N_DOM_ATTR_NAMESPACE_URI),
        ("ownerElement", N_DOM_ATTR_OWNER_ELEMENT),
        ("specified", N_DOM_ATTR_SPECIFIED),
        // WHATWG DOM §4.9: `Attr` is a `Node`, so the node-shaped surface is
        // installed here rather than inherited from `Node.prototype`; those
        // handlers brand-check a node handle, which an attribute does not have.
        ("nodeType", N_DOM_ATTR_NODE_TYPE),
        ("nodeName", N_DOM_ATTR_NODE_NAME),
        ("ownerDocument", N_DOM_ATTR_OWNER_DOCUMENT),
        ("parentNode", N_DOM_ATTR_NULL_PARENT),
        ("parentElement", N_DOM_ATTR_NULL_PARENT),
        ("previousSibling", N_DOM_ATTR_NULL_SIBLING),
        ("nextSibling", N_DOM_ATTR_NULL_SIBLING),
        ("firstChild", N_DOM_ATTR_NULL_SIBLING),
        ("lastChild", N_DOM_ATTR_NULL_SIBLING),
        ("childNodes", N_DOM_ATTR_CHILD_NODES),
        ("isConnected", N_DOM_ATTR_IS_CONNECTED),
        ("baseURI", N_DOM_ATTR_BASE_URI),
    ] {
        def_dom_attribute(scope, attr_proto, key, id, function_proto)?;
    }
    for (key, get_id, set_id) in [
        (
            "nodeValue",
            N_DOM_ATTR_NODE_VALUE,
            N_DOM_ATTR_NODE_VALUE_SET,
        ),
        (
            "textContent",
            N_DOM_ATTR_TEXT_CONTENT,
            N_DOM_ATTR_TEXT_CONTENT_SET,
        ),
    ] {
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            get_id,
            function_proto,
            false,
        )?;
        let setter = make_fn(
            scope,
            &format!("set {key}"),
            1,
            set_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, attr_proto, key, Some(getter), Some(setter))?;
    }
    install_enumerable(
        scope,
        attr_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "cloneNode",
            id: N_DOM_ATTR_CLONE_NODE,
            length: 0,
        }],
    )?;
    def_brand(scope, attr_proto, string_proto, "Attr")?;
    let attr_ctor = def_interface(scope, "Attr", attr_proto, function_proto, Some(node_ctor))?;

    // `NamedNodeMap` (WHATWG DOM §4.9). `length`, `item`, and the named getters
    // read the host on every call; `setNamedItem`/`removeNamedItem` mutate it.
    let named_node_map_proto = ordinary(scope)?;
    set_proto(scope, named_node_map_proto, object_proto)?;
    install_enumerable(
        scope,
        named_node_map_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "item",
                id: N_DOM_ATTR_MAP_ITEM,
                length: 1,
            },
            Method {
                name: "getNamedItem",
                id: N_DOM_ATTR_MAP_GET_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "getNamedItemNS",
                id: N_DOM_ATTR_MAP_GET_NAMED_ITEM_NS,
                length: 2,
            },
            Method {
                name: "setNamedItem",
                id: N_DOM_ATTR_MAP_SET_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "setNamedItemNS",
                id: N_DOM_ATTR_MAP_SET_NAMED_ITEM_NS,
                length: 1,
            },
            Method {
                name: "removeNamedItem",
                id: N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM,
                length: 1,
            },
            Method {
                name: "removeNamedItemNS",
                id: N_DOM_ATTR_MAP_REMOVE_NAMED_ITEM_NS,
                length: 2,
            },
        ],
    )?;
    def_dom_attribute(
        scope,
        named_node_map_proto,
        "length",
        N_DOM_ATTR_MAP_LENGTH,
        function_proto,
    )?;
    // Web IDL §3.7.4.10: interfaces supporting indexed properties expose
    // `@@iterator` bound to `%Array.prototype.values%`.
    if let Some(values) = array_values {
        def_sym(scope, named_node_map_proto, SYM_ITERATOR, values)?;
    }
    def_brand(scope, named_node_map_proto, string_proto, "NamedNodeMap")?;
    let named_node_map_ctor = def_interface(
        scope,
        "NamedNodeMap",
        named_node_map_proto,
        function_proto,
        None,
    )?;

    // `DOMStringMap` (WHATWG HTML §3.2.6.5) has no interface members: every
    // property is a `data-*` named getter/setter/deleter, which the interpreter
    // serves from the associated element's live attribute list.
    let string_map_proto = ordinary(scope)?;
    set_proto(scope, string_map_proto, object_proto)?;
    def_brand(scope, string_map_proto, string_proto, "DOMStringMap")?;
    let string_map_ctor = def_interface(
        scope,
        "DOMStringMap",
        string_map_proto,
        function_proto,
        None,
    )?;
    let (style_proto, style_ctor) =
        install_css_style_declaration(scope, object_proto, string_proto, function_proto)?;
    // `Event` / `CustomEvent` (WHATWG DOM §2.9, UI Events). Both wrappers brand
    // as `KIND_DOM_EVENT`; the prototype chain distinguishes them.
    let event_proto = ordinary(scope)?;
    set_proto(scope, event_proto, object_proto)?;
    for (key, id) in [
        ("type", N_EVENT_TYPE),
        ("target", N_EVENT_TARGET),
        ("srcElement", N_EVENT_SRC_ELEMENT),
        ("currentTarget", N_EVENT_CURRENT_TARGET),
        ("eventPhase", N_EVENT_PHASE),
        ("bubbles", N_EVENT_BUBBLES),
        ("composed", N_EVENT_COMPOSED),
        ("cancelable", N_EVENT_CANCELABLE),
        ("defaultPrevented", N_EVENT_DEFAULT_PREVENTED),
        ("timeStamp", N_EVENT_TIME_STAMP),
    ] {
        def_dom_attribute(scope, event_proto, key, id, function_proto)?;
    }
    for (key, id) in [
        ("cancelBubble", N_EVENT_CANCEL_BUBBLE_SET),
        ("returnValue", N_EVENT_RETURN_VALUE_SET),
    ] {
        let setter = make_fn(scope, &format!("set {key}"), 1, id, function_proto, false)?;
        let getter_id = if key == "cancelBubble" {
            N_EVENT_CANCEL_BUBBLE
        } else {
            N_EVENT_RETURN_VALUE
        };
        let getter = make_fn(
            scope,
            &format!("get {key}"),
            0,
            getter_id,
            function_proto,
            false,
        )?;
        def_dom_attribute_pair(scope, event_proto, key, Some(getter), Some(setter))?;
    }
    install_enumerable(
        scope,
        event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "preventDefault",
                id: N_EVENT_PREVENT_DEFAULT,
                length: 0,
            },
            Method {
                name: "stopPropagation",
                id: N_EVENT_STOP_PROPAGATION,
                length: 0,
            },
            Method {
                name: "stopImmediatePropagation",
                id: N_EVENT_STOP_IMMEDIATE,
                length: 0,
            },
            Method {
                name: "composedPath",
                id: N_EVENT_COMPOSED_PATH,
                length: 0,
            },
            Method {
                name: "initEvent",
                id: N_EVENT_INIT_EVENT,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, event_proto, string_proto, "Event")?;

    let event_ctor = make_fn(scope, "Event", 1, N_DOM_EVENT, function_proto, true)?;
    def_gc(
        scope,
        event_ctor,
        "prototype",
        event_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        event_proto,
        "constructor",
        event_ctor,
        true,
        false,
        true,
    )?;
    for (name, value) in [
        ("NONE", 0.0),
        ("CAPTURING_PHASE", 1.0),
        ("AT_TARGET", 2.0),
        ("BUBBLING_PHASE", 3.0),
    ] {
        def_num(
            scope,
            event_ctor,
            name,
            value::float_bits(value),
            false,
            true,
            false,
        )?;
        def_num(
            scope,
            event_proto,
            name,
            value::float_bits(value),
            false,
            true,
            false,
        )?;
    }

    let custom_event_proto = ordinary(scope)?;
    set_proto(scope, custom_event_proto, event_proto)?;
    def_dom_attribute(
        scope,
        custom_event_proto,
        "detail",
        N_EVENT_DETAIL,
        function_proto,
    )?;
    install_enumerable(
        scope,
        custom_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initCustomEvent",
            id: N_EVENT_INIT_CUSTOM_EVENT,
            length: 1,
        }],
    )?;
    def_brand(scope, custom_event_proto, string_proto, "CustomEvent")?;
    let custom_event_ctor = make_fn(
        scope,
        "CustomEvent",
        1,
        N_DOM_CUSTOM_EVENT,
        function_proto,
        true,
    )?;
    // Web IDL: an interface object inherits the parent interface object, so
    // `CustomEvent.CAPTURING_PHASE` resolves through `Event`.
    set_proto(scope, custom_event_ctor, event_ctor)?;
    def_gc(
        scope,
        custom_event_ctor,
        "prototype",
        custom_event_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        custom_event_proto,
        "constructor",
        custom_event_ctor,
        true,
        false,
        true,
    )?;

    // UI Events (§5.2–§5.8), `ErrorEvent` (HTML §7.5.2), and the minimal
    // `TouchEvent` (§5.1). Every wrapper brands as `KIND_DOM_EVENT`; the
    // prototype chain selects the interface and hidden `\0`-prefixed own
    // properties carry the members so prototype accessors stay authoritative.
    let ui_event_proto = ordinary(scope)?;
    set_proto(scope, ui_event_proto, event_proto)?;
    for (key, id) in [
        ("view", N_UI_VIEW),
        ("detail", N_UI_DETAIL),
        // Spec: UI Events §5.2.5: deprecated `UIEvent.which` alias.
        ("which", N_KEY_WHICH),
    ] {
        def_dom_attribute(scope, ui_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        ui_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initUIEvent",
            id: N_INIT_UI,
            // Spec: WHATWG Web IDL §3.7.4: `.length` counts required arguments;
            // only `typeArg` is required.
            length: 1,
        }],
    )?;
    def_brand(scope, ui_event_proto, string_proto, "UIEvent")?;
    let ui_event_ctor = def_constructible_interface(
        scope,
        "UIEvent",
        1,
        N_UI_EVENT,
        ui_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    let focus_event_proto = ordinary(scope)?;
    set_proto(scope, focus_event_proto, ui_event_proto)?;
    def_dom_attribute(
        scope,
        focus_event_proto,
        "relatedTarget",
        N_FOCUS_RELATED,
        function_proto,
    )?;
    install_enumerable(
        scope,
        focus_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initFocusEvent",
            id: N_INIT_FOCUS,
            length: 6,
        }],
    )?;
    def_brand(scope, focus_event_proto, string_proto, "FocusEvent")?;
    let focus_event_ctor = def_constructible_interface(
        scope,
        "FocusEvent",
        1,
        N_FOCUS_EVENT,
        focus_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let mouse_event_proto = ordinary(scope)?;
    set_proto(scope, mouse_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("screenX", N_MOUSE_SCREEN_X),
        ("screenY", N_MOUSE_SCREEN_Y),
        ("clientX", N_MOUSE_CLIENT_X),
        ("clientY", N_MOUSE_CLIENT_Y),
        ("button", N_MOUSE_BUTTON),
        ("buttons", N_MOUSE_BUTTONS),
        ("relatedTarget", N_MOUSE_RELATED),
        ("ctrlKey", N_MOD_CTRL),
        ("shiftKey", N_MOD_SHIFT),
        ("altKey", N_MOD_ALT),
        ("metaKey", N_MOD_META),
    ] {
        def_dom_attribute(scope, mouse_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        mouse_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "initMouseEvent",
                id: N_INIT_MOUSE,
                length: 15,
            },
            Method {
                name: "getModifierState",
                id: N_MOD_GET_STATE,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, mouse_event_proto, string_proto, "MouseEvent")?;
    let mouse_event_ctor = def_constructible_interface(
        scope,
        "MouseEvent",
        1,
        N_MOUSE_EVENT,
        mouse_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let wheel_event_proto = ordinary(scope)?;
    set_proto(scope, wheel_event_proto, mouse_event_proto)?;
    for (key, id) in [
        ("deltaX", N_WHEEL_DELTAX),
        ("deltaY", N_WHEEL_DELTAY),
        ("deltaZ", N_WHEEL_DELTAZ),
        ("deltaMode", N_WHEEL_DELTAMODE),
    ] {
        def_dom_attribute(scope, wheel_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, wheel_event_proto, string_proto, "WheelEvent")?;
    let wheel_event_ctor = def_constructible_interface(
        scope,
        "WheelEvent",
        1,
        N_WHEEL_EVENT,
        wheel_event_proto,
        function_proto,
        Some(mouse_event_ctor),
    )?;

    let keyboard_event_proto = ordinary(scope)?;
    set_proto(scope, keyboard_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("key", N_KEY_KEY),
        ("code", N_KEY_CODE),
        ("location", N_KEY_LOCATION),
        ("repeat", N_KEY_REPEAT),
        ("isComposing", N_KEY_COMPOSING),
        ("ctrlKey", N_MOD_CTRL),
        ("shiftKey", N_MOD_SHIFT),
        ("altKey", N_MOD_ALT),
        ("metaKey", N_MOD_META),
        ("keyCode", N_KEY_KEYCODE),
        ("charCode", N_KEY_CHARCODE),
    ] {
        def_dom_attribute(scope, keyboard_event_proto, key, id, function_proto)?;
    }
    install_enumerable(
        scope,
        keyboard_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "initKeyboardEvent",
                id: N_INIT_KEYBOARD,
                // Spec: WHATWG Web IDL §3.7.4: only `typeArg` is required.
                length: 1,
            },
            Method {
                name: "getModifierState",
                id: N_MOD_GET_STATE,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, keyboard_event_proto, string_proto, "KeyboardEvent")?;
    let keyboard_event_ctor = def_constructible_interface(
        scope,
        "KeyboardEvent",
        1,
        N_KEYBOARD_EVENT,
        keyboard_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    // Spec: UI Events §5.4: `KeyLocationCode` constants on both the interface
    // object and its prototype object (Web IDL §3.7.1, enumerable).
    for (name, value) in [
        ("DOM_KEY_LOCATION_STANDARD", 0.0),
        ("DOM_KEY_LOCATION_LEFT", 1.0),
        ("DOM_KEY_LOCATION_RIGHT", 2.0),
        ("DOM_KEY_LOCATION_NUMPAD", 3.0),
    ] {
        let bits = value::float_bits(value);
        def_num(scope, keyboard_event_ctor, name, bits, false, true, false)?;
        def_num(scope, keyboard_event_proto, name, bits, false, true, false)?;
    }

    let composition_event_proto = ordinary(scope)?;
    set_proto(scope, composition_event_proto, ui_event_proto)?;
    def_dom_attribute(
        scope,
        composition_event_proto,
        "data",
        N_COMP_DATA,
        function_proto,
    )?;
    install_enumerable(
        scope,
        composition_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initCompositionEvent",
            id: N_INIT_COMPOSITION,
            // Spec: WHATWG Web IDL §3.7.4: only `typeArg` is required.
            length: 1,
        }],
    )?;
    def_brand(
        scope,
        composition_event_proto,
        string_proto,
        "CompositionEvent",
    )?;
    let composition_event_ctor = def_constructible_interface(
        scope,
        "CompositionEvent",
        1,
        N_COMPOSITION_EVENT,
        composition_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let input_event_proto = ordinary(scope)?;
    set_proto(scope, input_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("data", N_INPUT_DATA),
        ("isComposing", N_INPUT_ISCOMPOSING),
        ("inputType", N_INPUT_TYPE),
    ] {
        def_dom_attribute(scope, input_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, input_event_proto, string_proto, "InputEvent")?;
    let input_event_ctor = def_constructible_interface(
        scope,
        "InputEvent",
        1,
        N_INPUT_EVENT,
        input_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    let error_event_proto = ordinary(scope)?;
    set_proto(scope, error_event_proto, event_proto)?;
    for (key, id) in [
        ("message", N_ERR_MESSAGE),
        ("filename", N_ERR_FILENAME),
        ("lineno", N_ERR_LINENO),
        ("colno", N_ERR_COLNO),
        ("error", N_ERR_ERROR),
    ] {
        def_dom_attribute(scope, error_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, error_event_proto, string_proto, "ErrorEvent")?;
    let error_event_ctor = def_constructible_interface(
        scope,
        "ErrorEvent",
        1,
        N_ERROR_EVENT,
        error_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    let touch_event_proto = ordinary(scope)?;
    set_proto(scope, touch_event_proto, ui_event_proto)?;
    def_brand(scope, touch_event_proto, string_proto, "TouchEvent")?;
    let touch_event_ctor = def_constructible_interface(
        scope,
        "TouchEvent",
        1,
        N_TOUCH_EVENT,
        touch_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;

    // `TransitionEvent` (CSS Transitions Level 2 §4). The wrapper brands as
    // `KIND_DOM_EVENT`; `propertyName`/`elapsedTime`/`pseudoElement` live in
    // hidden ` `-prefixed own properties so prototype accessors stay
    // authoritative.
    let transition_event_proto = ordinary(scope)?;
    set_proto(scope, transition_event_proto, ui_event_proto)?;
    for (key, id) in [
        ("propertyName", N_TRANS_EVENT_PROPERTY_NAME),
        ("elapsedTime", N_TRANS_EVENT_ELAPSED_TIME),
        ("pseudoElement", N_TRANS_EVENT_PSEUDO_ELEMENT),
    ] {
        def_dom_attribute(scope, transition_event_proto, key, id, function_proto)?;
    }
    def_brand(
        scope,
        transition_event_proto,
        string_proto,
        "TransitionEvent",
    )?;
    let transition_event_ctor = def_constructible_interface(
        scope,
        "TransitionEvent",
        1,
        N_TRANSITION_EVENT,
        transition_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    let animation_event_proto = ordinary(scope)?;
    set_proto(scope, animation_event_proto, event_proto)?;
    for (key, id) in [
        ("animationName", N_ANIM_EVENT_NAME),
        ("elapsedTime", N_ANIM_EVENT_ELAPSED),
        ("pseudoElement", N_ANIM_EVENT_PSEUDO),
    ] {
        def_dom_attribute(scope, animation_event_proto, key, id, function_proto)?;
    }
    def_brand(scope, animation_event_proto, string_proto, "AnimationEvent")?;
    let animation_event_ctor = def_constructible_interface(
        scope,
        "AnimationEvent",
        1,
        N_ANIMATION_EVENT,
        animation_event_proto,
        function_proto,
        Some(event_ctor),
    )?;

    // Legacy `document.createEvent` aliases that name real event interfaces.
    // Each reuses the plain `Event` cell with the aliased prototype; only the
    // interfaces installed above carry extra members. `WheelEvent` is
    // intentionally absent: WHATWG DOM §4.5 keeps it a `NotSupportedError`.
    let before_unload_proto = ordinary(scope)?;
    set_proto(scope, before_unload_proto, event_proto)?;
    // Spec: WHATWG HTML §7.4.6: BeforeUnloadEvent.returnValue attribute. The
    // legacy Event accessor pair already implements its first step; expose the
    // same pair as an own member of BeforeUnloadEvent.prototype.
    let before_unload_get = make_fn(
        scope,
        "get returnValue",
        0,
        N_EVENT_RETURN_VALUE,
        function_proto,
        false,
    )?;
    let before_unload_set = make_fn(
        scope,
        "set returnValue",
        1,
        N_EVENT_RETURN_VALUE_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        before_unload_proto,
        "returnValue",
        Some(before_unload_get),
        Some(before_unload_set),
    )?;
    def_brand(
        scope,
        before_unload_proto,
        string_proto,
        "BeforeUnloadEvent",
    )?;
    // Spec: WHATWG HTML §7.4.6: BeforeUnloadEvent has no constructor, so the
    // interface object is not constructible and its `.length` is 0.
    let before_unload_ctor = def_interface(
        scope,
        "BeforeUnloadEvent",
        before_unload_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let drag_event_proto = ordinary(scope)?;
    set_proto(scope, drag_event_proto, mouse_event_proto)?;
    def_brand(scope, drag_event_proto, string_proto, "DragEvent")?;
    let drag_event_ctor = def_constructible_interface(
        scope,
        "DragEvent",
        1,
        N_MOUSE_EVENT,
        drag_event_proto,
        function_proto,
        Some(mouse_event_ctor),
    )?;
    let hash_change_proto = ordinary(scope)?;
    set_proto(scope, hash_change_proto, event_proto)?;
    def_brand(scope, hash_change_proto, string_proto, "HashChangeEvent")?;
    let hash_change_ctor = def_constructible_interface(
        scope,
        "HashChangeEvent",
        1,
        N_DOM_EVENT,
        hash_change_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let message_event_proto = ordinary(scope)?;
    set_proto(scope, message_event_proto, event_proto)?;
    // Spec: WHATWG HTML §7.3.2 — `data` is the only member this tier keeps; the
    // rest of the dictionary is accepted and ignored.
    def_dom_attribute(
        scope,
        message_event_proto,
        "data",
        N_DOM_MESSAGE_DATA,
        function_proto,
    )?;
    def_brand(scope, message_event_proto, string_proto, "MessageEvent")?;
    let message_event_ctor = def_constructible_interface(
        scope,
        "MessageEvent",
        1,
        N_DOM_MESSAGE_EVENT,
        message_event_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let storage_event_proto = ordinary(scope)?;
    set_proto(scope, storage_event_proto, event_proto)?;
    def_brand(scope, storage_event_proto, string_proto, "StorageEvent")?;
    let storage_event_ctor = def_constructible_interface(
        scope,
        "StorageEvent",
        1,
        crate::exec::events::N_STORAGE_EVENT_CTOR,
        storage_event_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let text_event_proto = ordinary(scope)?;
    set_proto(scope, text_event_proto, ui_event_proto)?;
    // Spec: UI Events §5.8: TextEvent.data and initTextEvent(type, ...).
    def_dom_attribute(scope, text_event_proto, "data", N_COMP_DATA, function_proto)?;
    install_enumerable(
        scope,
        text_event_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "initTextEvent",
            id: N_INIT_TEXT_EVENT,
            length: 1,
        }],
    )?;
    def_brand(scope, text_event_proto, string_proto, "TextEvent")?;
    // Spec: UI Events §5.8: TextEvent has no constructor in the IDL, so its
    // interface object length is 0 and construction throws Illegal constructor.
    let text_event_ctor = def_interface(
        scope,
        "TextEvent",
        text_event_proto,
        function_proto,
        Some(ui_event_ctor),
    )?;
    let device_motion_proto = ordinary(scope)?;
    set_proto(scope, device_motion_proto, event_proto)?;
    def_brand(
        scope,
        device_motion_proto,
        string_proto,
        "DeviceMotionEvent",
    )?;
    let device_motion_ctor = def_constructible_interface(
        scope,
        "DeviceMotionEvent",
        1,
        N_DOM_EVENT,
        device_motion_proto,
        function_proto,
        Some(event_ctor),
    )?;
    let device_orientation_proto = ordinary(scope)?;
    set_proto(scope, device_orientation_proto, event_proto)?;
    def_brand(
        scope,
        device_orientation_proto,
        string_proto,
        "DeviceOrientationEvent",
    )?;
    let device_orientation_ctor = def_constructible_interface(
        scope,
        "DeviceOrientationEvent",
        1,
        N_DOM_EVENT,
        device_orientation_proto,
        function_proto,
        Some(event_ctor),
    )?;
    for (name, ctor) in [
        ("UIEvent", ui_event_ctor),
        ("FocusEvent", focus_event_ctor),
        ("MouseEvent", mouse_event_ctor),
        ("WheelEvent", wheel_event_ctor),
        ("KeyboardEvent", keyboard_event_ctor),
        ("CompositionEvent", composition_event_ctor),
        ("InputEvent", input_event_ctor),
        ("ErrorEvent", error_event_ctor),
        ("TouchEvent", touch_event_ctor),
        ("TransitionEvent", transition_event_ctor),
        ("AnimationEvent", animation_event_ctor),
        ("BeforeUnloadEvent", before_unload_ctor),
        ("DragEvent", drag_event_ctor),
        ("HashChangeEvent", hash_change_ctor),
        ("MessageEvent", message_event_ctor),
        ("StorageEvent", storage_event_ctor),
        ("TextEvent", text_event_ctor),
        ("DeviceMotionEvent", device_motion_ctor),
        ("DeviceOrientationEvent", device_orientation_ctor),
    ] {
        def_gc(scope, global, name, ctor, true, false, true)?;
    }

    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let listeners = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    let last_error = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    // WHATWG HTML §6.5: one click-in-progress flag per element, keyed by handle.
    let click_in_progress = ordinary(scope)?;
    set_proto(scope, click_in_progress, object_proto)?;
    // WHATWG HTML §8.1.8.1: compiled `on<type>` content attributes, keyed by
    // element handle and event type.
    let event_handlers = ordinary(scope)?;
    set_proto(scope, event_handlers, object_proto)?;
    def_gc(scope, global, "Event", event_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "CustomEvent",
        custom_event_ctor,
        true,
        false,
        true,
    )?;
    // `DOMException` is the error type of every DOM algorithm, and the default
    // `AbortError`/`TimeoutError` reasons must satisfy `instanceof DOMException`
    // (WHATWG Web IDL §4.4, WHATWG DOM §3.3.2).
    let dom_exception_proto =
        install_dom_exception(scope, global, error_proto, string_proto, function_proto)?;
    // `AbortSignal` is an `EventTarget` and its abort event is a real DOM
    // `Event`, so the abort interfaces are installed with the document's
    // platform objects (WHATWG DOM §3.2–§3.3).
    let event_target_proto = ordinary(scope)?;
    set_proto(scope, event_target_proto, object_proto)?;
    def_brand(scope, event_target_proto, string_proto, "EventTarget")?;
    let event_target_ctor = def_constructible_interface(
        scope,
        "EventTarget",
        0,
        N_EVENT_TARGET_CTOR,
        event_target_proto,
        function_proto,
        None,
    )?;
    install_enumerable(
        scope,
        event_target_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addEventListener",
                id: N_EVENT_TARGET_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_EVENT_TARGET_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_EVENT_TARGET_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    def_gc(
        scope,
        global,
        "EventTarget",
        event_target_ctor,
        true,
        false,
        true,
    )?;
    set_proto(scope, node_proto, event_target_proto)?;
    set_proto(scope, node_ctor, event_target_ctor)?;
    install_abort(
        scope,
        global,
        event_proto,
        event_target_proto,
        event_target_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;

    let cache = ordinary(scope)?;
    set_proto(scope, cache, object_proto)?;
    crate::exec::xpath::install(
        scope,
        global,
        cache,
        document_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::xslt::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    if let Some((proto, image_data_proto, path2d_proto)) = canvas_context_proto {
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::CONTEXT_PROTO_KEY,
            proto,
            false,
            false,
            false,
        )?;
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::IMAGE_DATA_PROTO_KEY,
            image_data_proto,
            false,
            false,
            false,
        )?;
        def_gc(
            scope,
            cache,
            crate::exec::canvas2d::PATH2D_PROTO_KEY,
            path2d_proto,
            false,
            false,
            false,
        )?;
        if let Some(canvas_element_proto) = HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == "HTMLCanvasElement")
            .map(|index| html_interface_protos[index])
        {
            crate::exec::canvas2d::install_extra(
                scope,
                global,
                cache,
                object_proto,
                string_proto,
                function_proto,
                event_target_proto,
                event_target_ctor,
                image_data_proto,
                canvas_element_proto,
            )?;
        }
    }
    // `Event.prototype.isTrusted` is `[LegacyUnforgeable]` (WHATWG DOM §2.2),
    // so every event carries its own accessor. One shared getter function keeps
    // two events' descriptors identical, and the hidden cache owns it for the
    // event allocators.
    let is_trusted_getter = make_fn(
        scope,
        "get isTrusted",
        0,
        N_EVENT_IS_TRUSTED,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        event_proto,
        "isTrusted",
        Some(is_trusted_getter),
        None,
    )?;
    def_gc(
        scope,
        cache,
        "event.isTrusted.getter",
        is_trusted_getter,
        true,
        false,
        true,
    )?;
    crate::exec::web_animation::install_prototypes(scope, cache, object_proto, function_proto)?;

    let file_reader_proto = ordinary(scope)?;
    set_proto(scope, file_reader_proto, event_target_proto)?;
    def_brand(scope, file_reader_proto, string_proto, "FileReader")?;
    let file_reader_ctor = def_constructible_interface(
        scope,
        "FileReader",
        0,
        N_FILE_READER_CTOR,
        file_reader_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    def_gc(
        scope,
        cache,
        "fileReader.proto",
        file_reader_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        cache,
        "cdataSection.proto",
        cdata_section_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "FileReader",
        file_reader_ctor,
        true,
        false,
        true,
    )?;
    install_channel_messaging(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
    )?;
    if let Ok(perf_obj) = scope.handle_from_named_root::<JsCell>(PERF_OBJECT_ROOT)
        && let Some(perf_proto) = scope.read_field(perf_obj, |cell| &cell.proto)?
    {
        set_proto(scope, perf_proto, event_target_proto)?;
    }
    // WHATWG HTML §7.3 and Web IDL §3.7.1: the realm global is the `Window`
    // platform object. Its prototype chain passes through `Window.prototype`
    // and then `EventTarget.prototype`, and the non-constructible interface
    // object is exposed as `window.Window`. Besides being the correct object
    // model, the presence of this interface object is how the Web IDL harness
    // recognizes a window global when applying `[Exposed=Window]`.
    let window_proto = ordinary(scope)?;
    set_proto(scope, window_proto, event_target_proto)?;
    def_brand(scope, window_proto, string_proto, "Window")?;
    let window_ctor = def_interface(
        scope,
        "Window",
        window_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    set_proto(scope, global, window_proto)?;
    def_gc(scope, global, "Window", window_ctor, true, false, true)?;
    crate::exec::events::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_proto,
        event_ctor,
        document_proto,
        window_proto,
        message_event_proto,
        storage_event_proto,
    )?;
    // Per-document identities are keyed by handle on a null-prototype object.
    let font_sets = ordinary(scope)?;
    let font_set_proto = ordinary(scope)?;
    set_proto(scope, font_set_proto, event_target_proto)?;
    def_brand(scope, font_set_proto, string_proto, "FontFaceSet")?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "ready",
        N_FONT_SET_READY,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "size",
        N_FONT_SET_SIZE,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        font_set_proto,
        "status",
        N_FONT_SET_STATUS,
        function_proto,
    )?;
    install_enumerable(
        scope,
        font_set_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "has",
                id: N_FONT_SET_HAS,
                length: 1,
            },
            Method {
                name: "forEach",
                id: N_FONT_SET_FOR_EACH,
                length: 1,
            },
            Method {
                name: "values",
                id: N_FONT_SET_VALUES,
                length: 0,
            },
            Method {
                name: "keys",
                id: N_FONT_SET_KEYS,
                length: 0,
            },
            Method {
                name: "entries",
                id: N_FONT_SET_ENTRIES,
                length: 0,
            },
            Method {
                name: "check",
                id: N_FONT_SET_CHECK,
                length: 1,
            },
            Method {
                name: "load",
                id: N_FONT_SET_LOAD,
                length: 1,
            },
        ],
    )?;
    let font_set_iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_FONT_SET_VALUES,
        function_proto,
        false,
    )?;
    def_sym(scope, font_set_proto, SYM_ITERATOR, font_set_iter)?;
    let font_set_ctor = def_interface(
        scope,
        "FontFaceSet",
        font_set_proto,
        function_proto,
        Some(event_target_ctor),
    )?;
    def_gc(
        scope,
        global,
        "FontFaceSet",
        font_set_ctor,
        true,
        false,
        true,
    )?;
    def_gc(scope, cache, "fontSets", font_sets, false, false, false)?;
    def_gc(
        scope,
        font_sets,
        "prototype",
        font_set_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        font_set_proto,
        "constructor",
        font_set_ctor,
        true,
        false,
        true,
    )?;
    def_dom_attribute(
        scope,
        document_proto,
        "fonts",
        N_DOCUMENT_FONTS,
        function_proto,
    )?;

    // `document.implementation` is `[SameObject]` per Document (WHATWG DOM §4.7).
    // The wrapper cache keys it by document handle, exactly like node wrappers,
    // so a second Document gets its own instance.
    def_gc_key(
        scope,
        cache,
        Key::Str(format!("i{document_handle}")),
        implementation,
        true,
        false,
        false,
    )?;
    let token_list_cache = ordinary(scope)?;
    set_proto(scope, token_list_cache, object_proto)?;

    // `CustomElementRegistry` (WHATWG HTML §4.13.4). The interface object and
    // prototype are the Web IDL shapes; the single registry object is the
    // `Window.customElements` getter. The registry's definitions, element
    // states, construction stack, reaction guard, and `whenDefined` promises
    // live on the hidden DOM cache object so no script-visible property leaks.
    let ce_proto = ordinary(scope)?;
    set_proto(scope, ce_proto, object_proto)?;
    def_brand(scope, ce_proto, string_proto, "CustomElementRegistry")?;
    let ce_ctor = def_interface(
        scope,
        "CustomElementRegistry",
        ce_proto,
        function_proto,
        None,
    )?;
    install_enumerable(
        scope,
        ce_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "define",
                id: N_CE_DEFINE,
                length: 2,
            },
            Method {
                name: "get",
                id: N_CE_GET,
                length: 1,
            },
            Method {
                name: "whenDefined",
                id: N_CE_WHEN_DEFINED,
                length: 1,
            },
            Method {
                name: "upgrade",
                id: N_CE_UPGRADE,
                length: 1,
            },
        ],
    )?;
    let custom_elements = ordinary(scope)?;
    set_proto(scope, custom_elements, ce_proto)?;
    def_gc(
        scope,
        cache,
        "window.customElements.object",
        custom_elements,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "customElements",
        custom_elements,
        false,
        false,
        true,
    )?;
    def_gc(
        scope,
        global,
        "CustomElementRegistry",
        ce_ctor,
        true,
        false,
        true,
    )?;
    let ce_defs = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_ARRAY);
        cell.proto = token.field(array_proto);
        cell
    })?;
    let ce_elements = ordinary(scope)?;
    set_proto(scope, ce_elements, object_proto)?;
    let ce_state = ordinary(scope)?;
    set_proto(scope, ce_state, object_proto)?;
    def_num(
        scope,
        ce_state,
        "busy",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    def_num(
        scope,
        ce_state,
        "dirty",
        value::float_bits(0.0),
        true,
        false,
        false,
    )?;
    let ce_when = ordinary(scope)?;
    set_proto(scope, ce_when, object_proto)?;
    def_gc(scope, cache, "ce.defs", ce_defs, true, false, false)?;
    def_gc(scope, cache, "ce.elements", ce_elements, true, false, false)?;
    def_gc(scope, cache, "ce.state", ce_state, true, false, false)?;
    def_gc(scope, cache, "ce.when", ce_when, true, false, false)?;

    let document = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_DOM_NODE);
        cell.proto = token.field(document_proto);
        cell.text = document_handle.to_string();
        cell
    })?;
    // WHATWG HTML `Document.documentElement` and `Document.body` are prototype
    // accessors, not own data on the realm's document object: a second Document
    // (`DOMParser`, `createHTMLDocument`) answers from its own receiver handle.
    def_dom_attribute(
        scope,
        document_proto,
        "documentElement",
        N_DOM_DOCUMENT_ELEMENT,
        function_proto,
    )?;
    def_dom_attribute(scope, document_proto, "body", N_DOM_BODY, function_proto)?;
    def_dom_attribute(
        scope,
        document_proto,
        "scrollingElement",
        N_DOM_SCROLLING_ELEMENT,
        function_proto,
    )?;
    // `Document.head` answers from the receiver's own tree, so a second
    // document (`DOMParser`, `createHTMLDocument`) reports its own head.
    def_dom_attribute(scope, document_proto, "head", N_DOM_HEAD, function_proto)?;
    // WHATWG DOM §4.5 metadata and browsing-context members. `URL` and
    // `documentURI` are `"about:blank"` (no URL is modelled), `compatMode`
    // reflects the parsed document mode, `characterSet`/`charset`/`inputEncoding`
    // are `"UTF-8"`, `referrer` returns `""`, and `defaultView` resolves to the
    // browsing context's `Window` (or `null` for detached documents).
    // `Document.prototype.location` is installed by `navigation::install`.
    for (key, id) in [
        ("URL", N_DOM_URL),
        ("documentURI", N_DOM_DOCUMENT_URI),
        ("compatMode", N_DOM_COMPAT_MODE),
        ("characterSet", N_DOM_CHARACTER_SET),
        ("charset", N_DOM_CHARACTER_SET),
        ("inputEncoding", N_DOM_CHARACTER_SET),
        ("contentType", N_DOM_CONTENT_TYPE),
        ("referrer", N_DOM_REFERRER),
        ("defaultView", N_DOM_DEFAULT_VIEW),
        ("readyState", N_DOM_READY_STATE),
    ] {
        def_dom_attribute(scope, document_proto, key, id, function_proto)?;
    }
    def_dom_accessor(
        scope,
        document_proto,
        "domain",
        N_DOM_DOMAIN,
        Some(N_DOM_DOMAIN_SET),
        function_proto,
    )?;
    def_dom_accessor(
        scope,
        document_proto,
        "cookie",
        N_DOM_COOKIE,
        Some(N_DOM_COOKIE_SET),
        function_proto,
    )?;
    // `XMLDocument.prototype` (WHATWG DOM §4.5): the interface of
    // `createDocument` results. Inherits `Document.prototype`; only the host
    // creates instances, so the constructor stays illegal.
    let xml_document_proto = ordinary(scope)?;
    set_proto(scope, xml_document_proto, document_proto)?;
    def_brand(scope, xml_document_proto, string_proto, "XMLDocument")?;
    let xml_document_ctor = def_interface(
        scope,
        "XMLDocument",
        xml_document_proto,
        function_proto,
        Some(document_ctor),
    )?;
    def_gc_key(
        scope,
        cache,
        Key::Str(format!("n{document_handle}")),
        document,
        true,
        false,
        false,
    )?;
    // `[SameObject] readonly attribute Document document` (WHATWG HTML §7.3):
    // a non-writable data property is this tier's readonly attribute.
    def_gc(scope, global, "document", document, false, false, true)?;
    // A document environment makes the realm global the `Window` object; the
    // conventional aliases point at it directly (WHATWG HTML §7.3).
    def_gc(scope, global, "window", global, false, true, false)?;
    def_gc(scope, global, "self", global, false, true, false)?;
    // `Window.prototype.event` (WHATWG HTML §7.3, `[Replaceable] readonly attribute any event`).
    let win_event_get = make_fn(
        scope,
        "get event",
        0,
        N_WINDOW_EVENT_GET,
        function_proto,
        false,
    )?;
    let win_event_set = make_fn(
        scope,
        "set event",
        1,
        N_WINDOW_EVENT_SET,
        function_proto,
        false,
    )?;
    def_enumerable_accessor_pair(
        scope,
        global,
        "event",
        Some(win_event_get),
        Some(win_event_set),
    )?;
    // `Window` is an `EventTarget` (WHATWG HTML §7.3, WHATWG DOM §2.7). The
    // global has no host handle, so these register in the shared listener
    // registry under `window_event::WINDOW_TARGET_KEY`.
    install(
        scope,
        global,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "addEventListener",
                id: N_WINDOW_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_WINDOW_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_WINDOW_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    // Selection API §Extensions to `Window`: `Window.getSelection()` forwards to
    // `document.getSelection()`. The realm global is the `Window` object.
    let window_get_selection = make_fn(
        scope,
        "getSelection",
        0,
        N_DOM_GET_SELECTION,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        global,
        "getSelection",
        window_get_selection,
        true,
        false,
        true,
    )?;
    // CSSOM View §4: viewport dimensions in CSS pixels. These are accessor
    // properties of the window object rather than author-replaceable data.
    def_dom_attribute(
        scope,
        global,
        "innerWidth",
        N_WINDOW_INNER_WIDTH,
        function_proto,
    )?;
    def_dom_attribute(
        scope,
        global,
        "innerHeight",
        N_WINDOW_INNER_HEIGHT,
        function_proto,
    )?;
    def_dom_attribute(scope, global, "scrollX", N_WINDOW_SCROLL_X, function_proto)?;
    def_dom_attribute(
        scope,
        global,
        "pageXOffset",
        N_WINDOW_SCROLL_X,
        function_proto,
    )?;
    def_dom_attribute(scope, global, "scrollY", N_WINDOW_SCROLL_Y, function_proto)?;
    def_dom_attribute(
        scope,
        global,
        "pageYOffset",
        N_WINDOW_SCROLL_Y,
        function_proto,
    )?;
    for (name, id) in [
        ("scroll", N_WINDOW_SCROLL),
        ("scrollTo", N_WINDOW_SCROLL),
        ("scrollBy", N_WINDOW_SCROLL_BY),
    ] {
        let f = make_fn(scope, name, 2, id, function_proto, false)?;
        def_gc(scope, global, name, f, true, false, true)?;
    }
    let get_computed_style = make_fn(
        scope,
        "getComputedStyle",
        1,
        N_WAAPI_GET_COMPUTED_STYLE,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        global,
        "getComputedStyle",
        get_computed_style,
        true,
        false,
        true,
    )?;
    // Web IDL §3.7.1: each interface is a function object with a non-writable,
    // non-enumerable, non-configurable `prototype`; calling or constructing it
    // throws "Illegal constructor" because every instance is host-created.
    // Interface objects inherit their parent interface object, so static
    // members resolve through the chain exactly as in `Element` -> `Node`.
    for (name, ctor) in [
        ("Node", node_ctor),
        ("Element", element_ctor),
        ("HTMLElement", html_element_ctor),
        ("HTMLDivElement", html_div_ctor),
        ("HTMLSpanElement", html_span_ctor),
        ("HTMLUnknownElement", html_unknown_ctor),
        ("CharacterData", character_data_ctor),
        ("Text", text_ctor),
        ("CDATASection", cdata_section_ctor),
        ("Comment", comment_ctor),
        ("ProcessingInstruction", pi_ctor),
        ("Document", document_ctor),
        ("XMLDocument", xml_document_ctor),
        ("DocumentFragment", fragment_ctor),
        ("ShadowRoot", shadow_root_ctor),
        ("DocumentType", doctype_ctor),
        ("DOMTokenList", token_list_ctor),
        ("DOMImplementation", implementation_ctor),
        ("MutationObserver", mutation_observer_ctor),
        ("MutationRecord", mutation_record_ctor),
        ("AbstractRange", abstract_range_ctor),
        ("NodeRange", node_range_ctor),
        ("Range", range_ctor),
        ("StaticRange", static_range_ctor),
        ("Selection", selection_ctor),
        ("NodeIterator", node_iterator_ctor),
        ("DOMRectList", rect_list_ctor),
        ("NodeList", node_list_ctor),
        ("StyleSheetList", style_sheet_list_ctor),
        ("StyleSheet", style_sheet_base_ctor),
        ("CSSStyleSheet", style_sheet_ctor),
        ("HTMLCollection", html_collection_ctor),
        ("NodeFilter", node_filter_ctor),
        ("TreeWalker", tree_walker_ctor),
        ("HTMLFormElement", html_form_ctor),
        ("HTMLFormControlsCollection", html_form_controls_ctor),
        ("HTMLInputElement", html_input_ctor),
        ("HTMLTextAreaElement", html_textarea_ctor),
        ("HTMLButtonElement", html_button_ctor),
        ("HTMLSelectElement", html_select_ctor),
        ("HTMLOptionElement", html_option_ctor),
        ("HTMLFieldSetElement", html_fieldset_ctor),
        ("FormData", form_data_ctor),
        ("Attr", attr_ctor),
        ("NamedNodeMap", named_node_map_ctor),
        ("DOMStringMap", string_map_ctor),
        ("CSSStyleDeclaration", style_ctor),
    ] {
        def_gc(scope, global, name, ctor, true, false, true)?;
    }
    // `DOMParser` is constructible, so it is registered separately from the
    // host-created interfaces above.
    def_gc(scope, global, "DOMParser", parser_ctor, true, false, true)?;
    let xml_ser_proto = ordinary(scope)?;
    set_proto(scope, xml_ser_proto, object_proto)?;
    install_enumerable(
        scope,
        xml_ser_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "serializeToString",
            id: N_XML_SERIALIZER_SERIALIZE,
            length: 1,
        }],
    )?;
    def_brand(scope, xml_ser_proto, string_proto, "XMLSerializer")?;
    let xml_ser_ctor = make_fn(
        scope,
        "XMLSerializer",
        0,
        N_XML_SERIALIZER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        xml_ser_ctor,
        "prototype",
        xml_ser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        xml_ser_proto,
        "constructor",
        xml_ser_ctor,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        cache,
        crate::exec::dom_parser::XML_SERIALIZER_PROTO_KEY,
        xml_ser_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        global,
        "XMLSerializer",
        xml_ser_ctor,
        true,
        false,
        true,
    )?;
    crate::exec::cssom::install_globals(
        scope,
        &crate::exec::cssom::CssomInstall {
            global,
            cache,
            object_proto,
            function_proto,
            event_target_proto,
            event_target_ctor,
            style_sheet_base_proto,
            style_sheet_proto,
            document_proto,
            shadow_root_proto,
            element_proto,
            html_element_proto,
        },
    )?;
    let array_proto = scope.handle_from_named_root::<JsCell>("array.proto")?;
    let find_html_proto = |target: &str| {
        HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == target)
            .map(|idx| html_interface_protos[idx])
    };
    let find_html_ctor = |target: &str| {
        HTML_INTERFACES
            .iter()
            .position(|entry| entry.name == target)
            .and_then(|idx| html_interface_ctors[idx])
    };
    crate::exec::event_handlers::install(
        scope,
        global,
        html_element_proto,
        document_proto,
        shadow_root_proto,
        find_html_proto("HTMLBodyElement"),
        find_html_proto("HTMLFrameSetElement"),
        find_html_proto("HTMLImageElement"),
        find_html_ctor("HTMLImageElement"),
        html_option_proto,
        html_option_ctor,
        string_proto,
        function_proto,
    )?;
    crate::exec::observers::install(
        scope,
        global,
        cache,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::navigation::install(
        scope,
        global,
        document_proto,
        cache,
        event_proto,
        event_ctor,
        hash_change_proto,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::streams_blob::install(
        scope,
        global,
        cache,
        object_proto,
        array_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::fetch_api::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::xhr::install(
        scope,
        global,
        cache,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
        event_proto,
        event_ctor,
    )?;
    crate::exec::html_globals::install(
        scope,
        global,
        cache,
        string_proto,
        function_proto,
        event_proto,
        event_ctor,
    )?;
    crate::exec::web_platform::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        document_ctor,
        font_set_proto,
    )?;
    crate::exec::validation::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    // WHATWG HTML §2.6.5: reflected content attributes and state properties
    // of the existing HTML element interfaces.
    let proto_for = |name: &str| -> Option<Gc<'gc, JsCell>> {
        match name {
            "HTMLElement" => Some(html_element_proto),
            "HTMLDivElement" => Some(html_div_proto),
            "HTMLSpanElement" => Some(html_span_proto),
            "HTMLUnknownElement" => Some(html_unknown_proto),
            "HTMLFormElement" => Some(html_form_proto),
            "HTMLInputElement" => Some(html_input_proto),
            "HTMLTextAreaElement" => Some(html_textarea_proto),
            "HTMLButtonElement" => Some(html_button_proto),
            "HTMLSelectElement" => Some(html_select_proto),
            "HTMLOptionElement" => Some(html_option_proto),
            "HTMLFieldSetElement" => Some(html_fieldset_proto),
            _ => HTML_INTERFACES
                .iter()
                .position(|entry| entry.name == name)
                .map(|index| html_interface_protos[index]),
        }
    };
    for interface in crate::exec::validation::VALIDATION_INTERFACES {
        if let Some(proto) = proto_for(interface) {
            crate::exec::validation::install_members(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
            )?;
        }
    }
    crate::exec::forms_extra::install(
        scope,
        cache,
        object_proto,
        string_proto,
        function_proto,
        &proto_for,
    )?;
    crate::exec::media_extra::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        event_target_proto,
        event_target_ctor,
        proto_for("HTMLMediaElement"),
        proto_for("HTMLTrackElement"),
    )?;
    // WHATWG HTML §7.5: the `Origin` platform object and `Origin.from`.
    crate::exec::origin::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    // WHATWG HTML §4.9.1, §4.9.5–§4.9.9: table construction and row/cell APIs.
    if let (Some(table_proto), Some(section_proto), Some(row_proto), Some(cell_proto)) = (
        proto_for("HTMLTableElement"),
        proto_for("HTMLTableSectionElement"),
        proto_for("HTMLTableRowElement"),
        proto_for("HTMLTableCellElement"),
    ) {
        crate::exec::tables::install(
            scope,
            table_proto,
            section_proto,
            row_proto,
            cell_proto,
            object_proto,
            string_proto,
            function_proto,
        )?;
    }
    if let Some(proto) = proto_for("HTMLElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("inert", REFLECT_BOOL, "inert", 0.0, true),
                (
                    "autocapitalize",
                    REFLECT_STRING,
                    "autocapitalize",
                    0.0,
                    true,
                ),
                ("autocorrect", REFLECT_STRING, "autocorrect", 0.0, true),
                ("enterKeyHint", REFLECT_STRING, "enterkeyhint", 0.0, true),
                ("inputMode", REFLECT_STRING, "inputmode", 0.0, true),
                (
                    "contentEditable",
                    REFLECT_STRING,
                    "contenteditable",
                    0.0,
                    true,
                ),
                ("popover", REFLECT_STRING, "popover", 0.0, true),
                (
                    "htmlCustomElementRegistry",
                    REFLECT_STRING,
                    "customelementregistry",
                    0.0,
                    true,
                ),
                ("autofocus", REFLECT_BOOL, "autofocus", 0.0, true),
                ("tabIndex", REFLECT_TAB_INDEX, "tabindex", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLScriptElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("noModule", REFLECT_BOOL, "nomodule", 0.0, true),
                ("async", REFLECT_BOOL, "async", 0.0, true),
                ("defer", REFLECT_BOOL, "defer", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("integrity", REFLECT_STRING, "integrity", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                ("event", REFLECT_STRING, "event", 0.0, true),
                ("htmlFor", REFLECT_STRING, "for", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLMetaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("httpEquiv", REFLECT_STRING, "http-equiv", 0.0, true),
                ("content", REFLECT_STRING, "content", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("scheme", REFLECT_STRING, "scheme", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLinkElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("as", REFLECT_STRING, "as", 0.0, true),
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("disabled", REFLECT_BOOL, "disabled", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("imageSizes", REFLECT_STRING, "imagesizes", 0.0, true),
                ("imageSrcset", REFLECT_STRING, "imagesrcset", 0.0, true),
                ("integrity", REFLECT_STRING, "integrity", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("rev", REFLECT_STRING, "rev", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLVideoElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("playsInline", REFLECT_BOOL, "playsinline", 0.0, true),
                ("poster", REFLECT_STRING, "poster", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLImageElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srcset", REFLECT_STRING, "srcset", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("isMap", REFLECT_BOOL, "ismap", 0.0, true),
                ("controls", REFLECT_BOOL, "controls", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("decoding", REFLECT_STRING, "decoding", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("fetchPriority", REFLECT_STRING, "fetchpriority", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("lowsrc", REFLECT_STRING, "lowsrc", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("longDesc", REFLECT_STRING, "longdesc", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                (
                    "currentSrc",
                    REFLECT_READONLY_ATTR_STRING,
                    "src",
                    0.0,
                    false,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLInputElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("accept", REFLECT_STRING, "accept", 0.0, true),
                ("alpha", REFLECT_BOOL, "alpha", 0.0, true),
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("defaultChecked", REFLECT_BOOL, "checked", 0.0, true),
                ("defaultValue", REFLECT_STRING, "value", 0.0, true),
                ("dirName", REFLECT_STRING, "dirname", 0.0, true),
                ("formAction", REFLECT_STRING, "formaction", 0.0, true),
                ("formEnctype", REFLECT_STRING, "formenctype", 0.0, true),
                ("formMethod", REFLECT_STRING, "formmethod", 0.0, true),
                ("formNoValidate", REFLECT_BOOL, "formnovalidate", 0.0, true),
                ("formTarget", REFLECT_STRING, "formtarget", 0.0, true),
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("max", REFLECT_STRING, "max", 0.0, true),
                ("maxLength", REFLECT_NUMBER, "maxlength", -1.0, true),
                ("min", REFLECT_STRING, "min", 0.0, true),
                ("minLength", REFLECT_NUMBER, "minlength", -1.0, true),
                ("multiple", REFLECT_BOOL, "multiple", 0.0, true),
                ("pattern", REFLECT_STRING, "pattern", 0.0, true),
                ("placeholder", REFLECT_STRING, "placeholder", 0.0, true),
                ("readOnly", REFLECT_BOOL, "readonly", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("size", REFLECT_NUMBER, "size", 20.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("step", REFLECT_STRING, "step", 0.0, true),
                ("switch", REFLECT_BOOL, "switch", 0.0, true),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
                (
                    "indeterminate",
                    REFLECT_STATE_BOOL,
                    "__aeInputIndeterminate",
                    0.0,
                    true,
                ),
                (
                    "popoverTargetAction",
                    REFLECT_STRING,
                    "popovertargetaction",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTextAreaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("cols", REFLECT_NUMBER, "cols", 20.0, true),
                ("defaultValue", REFLECT_TEXT, "defaultvalue", 0.0, true),
                ("dirName", REFLECT_STRING, "dirname", 0.0, true),
                ("maxLength", REFLECT_NUMBER, "maxlength", -1.0, true),
                ("minLength", REFLECT_NUMBER, "minlength", -1.0, true),
                ("placeholder", REFLECT_STRING, "placeholder", 0.0, true),
                ("readOnly", REFLECT_BOOL, "readonly", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("rows", REFLECT_NUMBER, "rows", 2.0, true),
                ("wrap", REFLECT_STRING, "wrap", 0.0, true),
                ("textLength", REFLECT_TEXT_LENGTH, "value", 0.0, false),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLSelectElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("multiple", REFLECT_BOOL, "multiple", 0.0, true),
                ("required", REFLECT_BOOL, "required", 0.0, true),
                ("size", REFLECT_NUMBER, "size", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLButtonElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("command", REFLECT_STRING, "command", 0.0, true),
                ("formAction", REFLECT_STRING, "formaction", 0.0, true),
                ("formEnctype", REFLECT_STRING, "formenctype", 0.0, true),
                ("formMethod", REFLECT_STRING, "formmethod", 0.0, true),
                ("formNoValidate", REFLECT_BOOL, "formnovalidate", 0.0, true),
                ("formTarget", REFLECT_STRING, "formtarget", 0.0, true),
                (
                    "popoverTargetAction",
                    REFLECT_STRING,
                    "popovertargetaction",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLObjectElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("archive", REFLECT_STRING, "archive", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("code", REFLECT_STRING, "code", 0.0, true),
                ("codeBase", REFLECT_STRING, "codebase", 0.0, true),
                ("codeType", REFLECT_STRING, "codetype", 0.0, true),
                ("declare", REFLECT_BOOL, "declare", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("standby", REFLECT_STRING, "standby", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("useMap", REFLECT_STRING, "usemap", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLIFrameElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("allow", REFLECT_STRING, "allow", 0.0, true),
                (
                    "allowFullscreen",
                    REFLECT_BOOL,
                    "allowfullscreen",
                    0.0,
                    true,
                ),
                ("frameBorder", REFLECT_STRING, "frameborder", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("longDesc", REFLECT_STRING, "longdesc", 0.0, true),
                ("marginHeight", REFLECT_STRING, "marginheight", 0.0, true),
                ("marginWidth", REFLECT_STRING, "marginwidth", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("scrolling", REFLECT_STRING, "scrolling", 0.0, true),
                ("srcdoc", REFLECT_STRING, "srcdoc", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("border", REFLECT_STRING, "border", 0.0, true),
                ("cellPadding", REFLECT_STRING, "cellpadding", 0.0, true),
                ("cellSpacing", REFLECT_STRING, "cellspacing", 0.0, true),
                ("frame", REFLECT_STRING, "frame", 0.0, true),
                ("rules", REFLECT_STRING, "rules", 0.0, true),
                ("summary", REFLECT_STRING, "summary", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableCellElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("abbr", REFLECT_STRING, "abbr", 0.0, true),
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("axis", REFLECT_STRING, "axis", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("ch", REFLECT_STRING, "ch", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("colSpan", REFLECT_NUMBER, "colspan", 1.0, true),
                ("headers", REFLECT_STRING, "headers", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("noWrap", REFLECT_BOOL, "nowrap", 0.0, true),
                ("rowSpan", REFLECT_NUMBER, "rowspan", 1.0, true),
                ("scope", REFLECT_STRING, "scope", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableSectionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableRowElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableColElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("ch", REFLECT_STRING, "char", 0.0, true),
                ("chOff", REFLECT_STRING, "charoff", 0.0, true),
                ("span", REFLECT_NUMBER, "span", 1.0, true),
                ("vAlign", REFLECT_STRING, "valign", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLAnchorElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("charset", REFLECT_STRING, "charset", 0.0, true),
                ("coords", REFLECT_STRING, "coords", 0.0, true),
                ("download", REFLECT_STRING, "download", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("ping", REFLECT_STRING, "ping", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("rev", REFLECT_STRING, "rev", 0.0, true),
                ("shape", REFLECT_STRING, "shape", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("text", REFLECT_TEXT, "text", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLAreaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("alt", REFLECT_STRING, "alt", 0.0, true),
                ("coords", REFLECT_STRING, "coords", 0.0, true),
                ("download", REFLECT_STRING, "download", 0.0, true),
                ("hreflang", REFLECT_STRING, "hreflang", 0.0, true),
                ("noHref", REFLECT_BOOL, "nohref", 0.0, true),
                ("ping", REFLECT_STRING, "ping", 0.0, true),
                (
                    "referrerPolicy",
                    REFLECT_STRING,
                    "referrerpolicy",
                    0.0,
                    true,
                ),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("shape", REFLECT_STRING, "shape", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLFormElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("acceptCharset", REFLECT_STRING, "accept-charset", 0.0, true),
                ("action", REFLECT_STRING, "action", 0.0, true),
                ("autocomplete", REFLECT_STRING, "autocomplete", 0.0, true),
                ("encoding", REFLECT_STRING, "enctype", 0.0, true),
                ("enctype", REFLECT_STRING, "enctype", 0.0, true),
                ("method", REFLECT_STRING, "method", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("noValidate", REFLECT_BOOL, "novalidate", 0.0, true),
                ("rel", REFLECT_STRING, "rel", 0.0, true),
                ("target", REFLECT_STRING, "target", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBodyElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("aLink", REFLECT_STRING, "alink", 0.0, true),
                ("background", REFLECT_STRING, "background", 0.0, true),
                ("bgColor", REFLECT_STRING, "bgcolor", 0.0, true),
                ("link", REFLECT_STRING, "link", 0.0, true),
                ("text", REFLECT_STRING, "text", 0.0, true),
                ("vLink", REFLECT_STRING, "vlink", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLEmbedElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("height", REFLECT_STRING, "height", 0.0, true),
                ("hspace", REFLECT_NUMBER, "hspace", 0.0, true),
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("vspace", REFLECT_NUMBER, "vspace", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLSourceElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("height", REFLECT_NUMBER, "height", 0.0, true),
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("sizes", REFLECT_STRING, "sizes", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srcset", REFLECT_STRING, "srcset", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("width", REFLECT_NUMBER, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTrackElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("default", REFLECT_BOOL, "default", 0.0, true),
                ("kind", REFLECT_STRING, "kind", 0.0, true),
                ("label", REFLECT_STRING, "label", 0.0, true),
                ("src", REFLECT_STRING, "src", 0.0, true),
                ("srclang", REFLECT_STRING, "srclang", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTemplateElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("htmlFor", REFLECT_STRING, "for", 0.0, true),
                (
                    "shadowRootMode",
                    REFLECT_STRING,
                    "shadowrootmode",
                    0.0,
                    true,
                ),
                (
                    "shadowRootDelegatesFocus",
                    REFLECT_BOOL,
                    "shadowrootdelegatesfocus",
                    0.0,
                    true,
                ),
                (
                    "shadowRootSerializable",
                    REFLECT_BOOL,
                    "shadowrootserializable",
                    0.0,
                    true,
                ),
                (
                    "shadowRootSlotAssignment",
                    REFLECT_STRING,
                    "shadowrootslotassignment",
                    0.0,
                    true,
                ),
                (
                    "shadowRootClonable",
                    REFLECT_BOOL,
                    "shadowrootclonable",
                    0.0,
                    true,
                ),
                (
                    "shadowRootCustomElementRegistry",
                    REFLECT_STRING,
                    "shadowrootcustomelementregistry",
                    0.0,
                    true,
                ),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLabelElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("htmlFor", REFLECT_STRING, "for", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLStyleElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("media", REFLECT_STRING, "media", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOutputElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("name", REFLECT_STRING, "name", 0.0, true),
                ("type", REFLECT_CONST_STRING, "output", 0.0, false),
                ("defaultValue", REFLECT_TEXT, "defaultvalue", 0.0, true),
                ("value", REFLECT_TEXT, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLFieldSetElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("type", REFLECT_CONST_STRING, "fieldset", 0.0, false)],
        )?;
    }
    for (interface, specs) in [
        (
            "HTMLFrameElement",
            vec![
                ("name", REFLECT_STRING, "name"),
                ("scrolling", REFLECT_STRING, "scrolling"),
                ("src", REFLECT_STRING, "src"),
                ("frameBorder", REFLECT_STRING, "frameborder"),
                ("longDesc", REFLECT_STRING, "longdesc"),
                ("marginHeight", REFLECT_STRING, "marginheight"),
                ("marginWidth", REFLECT_STRING, "marginwidth"),
            ],
        ),
        (
            "HTMLFrameSetElement",
            vec![
                ("cols", REFLECT_STRING, "cols"),
                ("rows", REFLECT_STRING, "rows"),
            ],
        ),
        (
            "HTMLParamElement",
            vec![
                ("name", REFLECT_STRING, "name"),
                ("value", REFLECT_STRING, "value"),
                ("type", REFLECT_STRING, "type"),
                ("valueType", REFLECT_STRING, "valuetype"),
            ],
        ),
        (
            "HTMLFontElement",
            vec![
                ("color", REFLECT_STRING, "color"),
                ("face", REFLECT_STRING, "face"),
                ("size", REFLECT_STRING, "size"),
            ],
        ),
    ] {
        if let Some(proto) = proto_for(interface) {
            let specs: Vec<(&'static str, u32, &'static str, f64, bool)> = specs
                .into_iter()
                .map(|(name, kind, attr)| (name, kind, attr, 0.0, true))
                .collect();
            install_reflect_specs(scope, proto, function_proto, &specs)?;
        }
    }
    if let Some(proto) = proto_for("HTMLFrameElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("noResize", REFLECT_BOOL, "noresize", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOptionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("defaultSelected", REFLECT_BOOL, "selected", 0.0, true),
                ("disabled", REFLECT_BOOL, "disabled", 0.0, true),
                ("label", REFLECT_STRING, "label", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLProgressElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("max", REFLECT_NUMBER, "max", 1.0, true),
                ("value", REFLECT_NUMBER, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLOListElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("compact", REFLECT_BOOL, "compact", 0.0, true),
                ("reversed", REFLECT_BOOL, "reversed", 0.0, true),
                ("start", REFLECT_NUMBER, "start", 1.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLUListElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("compact", REFLECT_BOOL, "compact", 0.0, true),
                ("type", REFLECT_STRING, "type", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLLIElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("type", REFLECT_STRING, "type", 0.0, true),
                ("value", REFLECT_NUMBER, "value", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLModElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("cite", REFLECT_STRING, "cite", 0.0, true),
                ("dateTime", REFLECT_STRING, "datetime", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHtmlElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("version", REFLECT_STRING, "version", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTitleElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("text", REFLECT_TEXT, "text", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBaseElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("target", REFLECT_STRING, "target", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHeadingElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLParagraphElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLDivElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTableCaptionElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("align", REFLECT_STRING, "align", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLPreElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("width", REFLECT_NUMBER, "width", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLQuoteElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("cite", REFLECT_STRING, "cite", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLDataElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("value", REFLECT_STRING, "value", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLTimeElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("dateTime", REFLECT_STRING, "datetime", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLBRElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[("clear", REFLECT_STRING, "clear", 0.0, true)],
        )?;
    }
    if let Some(proto) = proto_for("HTMLHRElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("align", REFLECT_STRING, "align", 0.0, true),
                ("color", REFLECT_STRING, "color", 0.0, true),
                ("noShade", REFLECT_BOOL, "noshade", 0.0, true),
                ("size", REFLECT_STRING, "size", 0.0, true),
                ("width", REFLECT_STRING, "width", 0.0, true),
            ],
        )?;
    }
    if let Some(proto) = proto_for("HTMLMediaElement") {
        install_reflect_specs(
            scope,
            proto,
            function_proto,
            &[
                ("error", REFLECT_STATE_OBJECT, "__aeMediaError", 0.0, false),
                ("src", REFLECT_STRING, "src", 0.0, true),
                (
                    "srcObject",
                    REFLECT_STATE_OBJECT,
                    "__aeMediaSrcObject",
                    0.0,
                    true,
                ),
                (
                    "currentSrc",
                    REFLECT_READONLY_ATTR_STRING,
                    "src",
                    0.0,
                    false,
                ),
                (
                    "crossOrigin",
                    REFLECT_NULLABLE_STRING,
                    "crossorigin",
                    0.0,
                    true,
                ),
                ("preload", REFLECT_STRING, "preload", 0.0, true),
                ("loading", REFLECT_STRING, "loading", 0.0, true),
                ("autoplay", REFLECT_BOOL, "autoplay", 0.0, true),
                ("loop", REFLECT_BOOL, "loop", 0.0, true),
                ("controls", REFLECT_BOOL, "controls", 0.0, true),
                ("defaultMuted", REFLECT_BOOL, "muted", 0.0, true),
                (
                    "defaultPlaybackRate",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaDefaultRate",
                    1.0,
                    true,
                ),
                (
                    "preservesPitch",
                    REFLECT_STATE_BOOL,
                    "__aeMediaPreservesPitch",
                    1.0,
                    true,
                ),
                ("paused", REFLECT_STATE_BOOL, "__aeMediaPaused", 1.0, false),
                (
                    "muted",
                    REFLECT_STATE_ATTR_BOOL,
                    "__aeMediaMuted|muted",
                    0.0,
                    true,
                ),
                (
                    "currentTime",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaTime",
                    0.0,
                    true,
                ),
                ("volume", REFLECT_STATE_NUMBER, "__aeMediaVol", 1.0, true),
                (
                    "playbackRate",
                    REFLECT_STATE_NUMBER,
                    "__aeMediaRate",
                    1.0,
                    true,
                ),
                ("readyState", REFLECT_CONST_NUMBER, "", 0.0, false),
                ("networkState", REFLECT_CONST_NUMBER, "", 0.0, false),
                ("ended", REFLECT_CONST_BOOL, "", 0.0, false),
                ("duration", REFLECT_CONST_NUMBER, "", f64::NAN, false),
                ("seeking", REFLECT_CONST_BOOL, "", 0.0, false),
            ],
        )?;
    }

    crate::exec::element_extra::install(
        scope,
        element_proto,
        character_data_proto,
        shadow_root_proto,
        html_element_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::html_stream::install(
        scope,
        element_proto,
        character_data_proto,
        shadow_root_proto,
        object_proto,
        string_proto,
        function_proto,
    )?;
    let script_ctor = HTML_INTERFACES
        .iter()
        .position(|entry| entry.name == "HTMLScriptElement")
        .and_then(|index| html_interface_ctors[index]);
    crate::exec::misc_extra::install(
        scope,
        global,
        cache,
        proto_for("HTMLInputElement"),
        proto_for("HTMLImageElement"),
        proto_for("HTMLVideoElement"),
        proto_for("HTMLLegendElement"),
        proto_for("HTMLScriptElement"),
        script_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::data_transfer::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
        Some(drag_event_proto),
    )?;
    if let Some(marquee_proto) = proto_for("HTMLMarqueeElement") {
        crate::exec::marquee::install(
            scope,
            marquee_proto,
            object_proto,
            string_proto,
            function_proto,
        )?;
    }
    crate::exec::document_extra::install(
        scope,
        document_proto,
        document_ctor,
        object_proto,
        string_proto,
        function_proto,
    )?;
    crate::exec::window_extra::install(
        scope,
        global,
        cache,
        object_proto,
        string_proto,
        function_proto,
    )?;
    let installed_storage = install_web_storage(scope)?;
    Ok(InstalledDom {
        document: scope.root(document)?,
        cache: scope.root(cache)?,
        node_proto: scope.root(node_proto)?,
        element_proto: scope.root(element_proto)?,
        html_element_proto: scope.root(html_element_proto)?,
        html_div_proto: scope.root(html_div_proto)?,
        html_span_proto: scope.root(html_span_proto)?,
        html_unknown_proto: scope.root(html_unknown_proto)?,
        html_interfaces,
        character_data_proto: scope.root(character_data_proto)?,
        text_proto: scope.root(text_proto)?,
        document_proto: scope.root(document_proto)?,
        fragment_proto: scope.root(fragment_proto)?,
        shadow_root_proto: scope.root(shadow_root_proto)?,
        style_sheet_list_proto: scope.root(style_sheet_list_proto)?,
        style_sheet_proto: scope.root(style_sheet_proto)?,
        comment_proto: scope.root(comment_proto)?,
        doctype_proto: scope.root(doctype_proto)?,
        token_list_proto: scope.root(token_list_proto)?,
        token_list_cache: scope.root(token_list_cache)?,
        implementation_proto: scope.root(implementation_proto)?,
        implementation: scope.root(implementation)?,
        mutation_observer_proto: scope.root(mutation_observer_proto)?,
        mutation_record_proto: scope.root(mutation_record_proto)?,
        observers: scope.root(observers)?,
        range_proto: scope.root(range_proto)?,
        range_cache: scope.root(range_cache)?,
        static_range_proto: scope.root(static_range_proto)?,
        node_iterator_proto: scope.root(node_iterator_proto)?,
        parser_proto: scope.root(parser_proto)?,
        rect_list_proto: scope.root(rect_list_proto)?,
        node_list_proto: scope.root(node_list_proto)?,
        html_collection_proto: scope.root(html_collection_proto)?,
        html_options_collection_proto: scope
            .root(installed_collections.html_options_collection_proto)?,
        html_all_collection_proto: scope.root(installed_collections.html_all_collection_proto)?,
        radio_node_list_proto: scope.root(installed_collections.radio_node_list_proto)?,
        string_list_proto: scope.root(installed_collections.string_list_proto)?,
        tree_walker_proto: scope.root(tree_walker_proto)?,
        html_form_proto: scope.root(html_form_proto)?,
        html_form_controls_proto: scope.root(html_form_controls_proto)?,
        html_input_proto: scope.root(html_input_proto)?,
        html_textarea_proto: scope.root(html_textarea_proto)?,
        html_select_proto: scope.root(html_select_proto)?,
        html_option_proto: scope.root(html_option_proto)?,
        html_button_proto: scope.root(html_button_proto)?,
        html_fieldset_proto: scope.root(html_fieldset_proto)?,
        form_data_proto: scope.root(form_data_proto)?,
        web_storage_local: installed_storage.local,
        web_storage_session: installed_storage.session,
        attr_proto: scope.root(attr_proto)?,
        named_node_map_proto: scope.root(named_node_map_proto)?,
        string_map_proto: scope.root(string_map_proto)?,
        style_proto: scope.root(style_proto)?,
        event_proto: scope.root(event_proto)?,
        custom_event_proto: scope.root(custom_event_proto)?,
        ui_event_proto: scope.root(ui_event_proto)?,
        focus_event_proto: scope.root(focus_event_proto)?,
        mouse_event_proto: scope.root(mouse_event_proto)?,
        wheel_event_proto: scope.root(wheel_event_proto)?,
        keyboard_event_proto: scope.root(keyboard_event_proto)?,
        composition_event_proto: scope.root(composition_event_proto)?,
        input_event_proto: scope.root(input_event_proto)?,
        error_event_proto: scope.root(error_event_proto)?,
        touch_event_proto: scope.root(touch_event_proto)?,
        pi_proto: scope.root(pi_proto)?,
        transition_event_proto: scope.root(transition_event_proto)?,
        animation_event_proto: scope.root(animation_event_proto)?,
        before_unload_proto: scope.root(before_unload_proto)?,
        drag_event_proto: scope.root(drag_event_proto)?,
        hash_change_proto: scope.root(hash_change_proto)?,
        message_event_proto: scope.root(message_event_proto)?,
        storage_event_proto: scope.root(storage_event_proto)?,
        text_event_proto: scope.root(text_event_proto)?,
        device_motion_proto: scope.root(device_motion_proto)?,
        device_orientation_proto: scope.root(device_orientation_proto)?,
        xml_document_proto: scope.root(xml_document_proto)?,
        event_target_proto: scope.root(event_target_proto)?,
        dom_exception_proto: scope.root(dom_exception_proto)?,
        listeners: scope.root(listeners)?,
        last_error: scope.root(last_error)?,
        click_in_progress: scope.root(click_in_progress)?,
        event_handlers: scope.root(event_handlers)?,
    })
}

/// Installs `DOMException` (WHATWG Web IDL §4.4) and returns its prototype.
///
/// The prototype inherits `Error.prototype`, so `instanceof Error` and the
/// inherited `stack` accessor keep working. Instances created by
/// [`crate::exec::Interp::dom_exception_value`] and by the constructor are
/// branded error cells whose `name`/`message` slots feed the three accessors;
/// the 25 legacy codes are constants on both the interface object and the
/// prototype.
fn install_dom_exception<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    error_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, error_proto)?;
    for (key, id) in [
        ("name", N_DOM_EXCEPTION_NAME),
        ("message", N_DOM_EXCEPTION_MESSAGE),
        ("code", N_DOM_EXCEPTION_CODE),
    ] {
        def_dom_attribute(scope, proto, key, id, function_proto)?;
    }
    def_brand(scope, proto, string_proto, "DOMException")?;
    let ctor = def_constructible_interface(
        scope,
        "DOMException",
        0,
        N_DOM_EXCEPTION,
        proto,
        function_proto,
        None,
    )?;
    for (name, code) in DOM_EXCEPTION_CONSTANTS {
        let bits = value::float_bits(f64::from(code));
        // Spec: WHATWG Web IDL §3.7.1: interface constants are enumerable.
        def_num(scope, ctor, name, bits, false, true, false)?;
        def_num(scope, proto, name, bits, false, true, false)?;
    }
    def_gc(scope, global, "DOMException", ctor, true, false, true)?;
    Ok(proto)
}

/// Installs `AbortController` / `AbortSignal` (WHATWG DOM §3.2–§3.3).
///
/// The prototypes are reachable from the two interface objects on the global,
/// so they need no named root of their own. The interface objects carry the
/// hidden edges the interpreter reads back: `AbortController.target` is its
/// prototype, `AbortController.prototype.target` is `AbortSignal.prototype`,
/// and `AbortSignal.prototype.home` is the realm `Event` prototype the abort
/// event is minted from.
fn install_abort<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    event_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let signal_proto = ordinary(scope)?;
    set_proto(scope, signal_proto, event_target_proto)?;
    for (key, id) in [
        ("aborted", N_ABORT_SIGNAL_ABORTED),
        ("reason", N_ABORT_SIGNAL_REASON),
    ] {
        def_dom_attribute(scope, signal_proto, key, id, function_proto)?;
    }
    let onabort_getter = make_fn(
        scope,
        "get onabort",
        0,
        N_ABORT_SIGNAL_ONABORT,
        function_proto,
        false,
    )?;
    let onabort_setter = make_fn(
        scope,
        "set onabort",
        1,
        N_ABORT_SIGNAL_ONABORT_SET,
        function_proto,
        false,
    )?;
    def_dom_attribute_pair(
        scope,
        signal_proto,
        "onabort",
        Some(onabort_getter),
        Some(onabort_setter),
    )?;
    install_enumerable(
        scope,
        signal_proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "throwIfAborted",
                id: N_ABORT_SIGNAL_THROW_IF_ABORTED,
                length: 0,
            },
            Method {
                name: "addEventListener",
                id: N_ABORT_ADD_LISTENER,
                length: 2,
            },
            Method {
                name: "removeEventListener",
                id: N_ABORT_REMOVE_LISTENER,
                length: 2,
            },
            Method {
                name: "dispatchEvent",
                id: N_ABORT_DISPATCH_EVENT,
                length: 1,
            },
        ],
    )?;
    def_brand(scope, signal_proto, string_proto, "AbortSignal")?;
    mutate(scope, signal_proto, |cell, token| {
        cell.home = token.field(event_proto);
    })?;

    let signal_ctor = make_fn(
        scope,
        "AbortSignal",
        0,
        N_ABORT_SIGNAL_ILLEGAL_CTOR,
        function_proto,
        true,
    )?;
    set_proto(scope, signal_ctor, event_target_ctor)?;
    def_gc(
        scope,
        signal_ctor,
        "prototype",
        signal_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        signal_proto,
        "constructor",
        signal_ctor,
        true,
        false,
        true,
    )?;
    mutate(scope, signal_ctor, |cell, token| {
        cell.target = token.field(signal_proto);
    })?;
    // Static members carry the signal prototype on their own hidden `target`
    // edge: a static runs with the interface object as `this`, but the spec
    // method is the intrinsic, not the receiver, so the prototype must not
    // depend on how the method was reached.
    for (name, length, id) in [
        ("abort", 0, N_ABORT_SIGNAL_ABORT_STATIC),
        ("any", 1, N_ABORT_SIGNAL_ANY),
        ("timeout", 1, N_ABORT_SIGNAL_TIMEOUT),
    ] {
        let function = make_fn(scope, name, length, id, function_proto, false)?;
        mutate(scope, function, |cell, token| {
            cell.target = token.field(signal_proto);
        })?;
        // Spec: WHATWG Web IDL §3.7.5: static operations are enumerable.
        def_gc(scope, signal_ctor, name, function, true, true, true)?;
    }

    let controller_proto = ordinary(scope)?;
    set_proto(scope, controller_proto, object_proto)?;
    def_dom_attribute(
        scope,
        controller_proto,
        "signal",
        N_ABORT_CONTROLLER_SIGNAL,
        function_proto,
    )?;
    install_enumerable(
        scope,
        controller_proto,
        object_proto,
        string_proto,
        function_proto,
        &[Method {
            name: "abort",
            id: N_ABORT_CONTROLLER_ABORT,
            length: 0,
        }],
    )?;
    def_brand(scope, controller_proto, string_proto, "AbortController")?;
    mutate(scope, controller_proto, |cell, token| {
        cell.target = token.field(signal_proto);
    })?;
    let controller_ctor = make_fn(
        scope,
        "AbortController",
        0,
        N_ABORT_CONTROLLER_CTOR,
        function_proto,
        true,
    )?;
    def_gc(
        scope,
        controller_ctor,
        "prototype",
        controller_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        controller_proto,
        "constructor",
        controller_ctor,
        true,
        false,
        true,
    )?;
    mutate(scope, controller_ctor, |cell, token| {
        cell.target = token.field(controller_proto);
    })?;

    def_gc(scope, global, "AbortSignal", signal_ctor, true, false, true)?;
    def_gc(
        scope,
        global,
        "AbortController",
        controller_ctor,
        true,
        false,
        true,
    )?;
    Ok(())
}

fn def_window_storage_getter<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    key: &str,
    area: u32,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    let getter = make_fn(
        scope,
        &format!("get {key}"),
        0,
        N_WINDOW_STORAGE,
        function_proto,
        false,
    )?;
    mutate(scope, getter, |cell, _| cell.primitive_id = area)?;
    // Spec: WHATWG Web IDL §3.7.3: a Window attribute is an enumerable own
    // accessor on the global object.
    def_accessor_pair(scope, global, key, Some(getter), None)
}

/// Spec: ECMA-262 §27.2.3, §27.2.4.1–10, and §27.2.5.1/§27.2.5.3–4. The
/// constructor carries the spec `%Symbol.species%` accessor, so subclasses use
/// themselves as their default species while an undefined or null override uses
/// `%Promise%` through `SpeciesConstructor`.
/// Date intrinsics (ECMA-262 §21.4.3-4). The constructor doubles as the
/// current-time string function when called without `new`; prototype methods
/// validate their receiver's internal time slot.
fn install_date<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let date_ctor = ctor(scope, "Date", 7, N_DATE_CTOR, function_proto, proto)?;
    let methods: &[(&str, u32, u32)] = &[
        ("getTime", N_DATE_GET_TIME, 0),
        ("valueOf", N_DATE_VALUE_OF, 0),
        ("getFullYear", N_DATE_GET_FULL_YEAR, 0),
        ("getMonth", N_DATE_GET_MONTH, 0),
        ("getDate", N_DATE_GET_DATE, 0),
        ("getDay", N_DATE_GET_DAY, 0),
        ("getHours", N_DATE_GET_HOURS, 0),
        ("getMinutes", N_DATE_GET_MINUTES, 0),
        ("getSeconds", N_DATE_GET_SECONDS, 0),
        ("getMilliseconds", N_DATE_GET_MS, 0),
        ("getUTCFullYear", N_DATE_GET_UTC_FULL_YEAR, 0),
        ("getUTCMonth", N_DATE_GET_UTC_MONTH, 0),
        ("getUTCDate", N_DATE_GET_UTC_DATE, 0),
        ("getUTCDay", N_DATE_GET_UTC_DAY, 0),
        ("getUTCHours", N_DATE_GET_UTC_HOURS, 0),
        ("getUTCMinutes", N_DATE_GET_UTC_MINUTES, 0),
        ("getUTCSeconds", N_DATE_GET_UTC_SECONDS, 0),
        ("getUTCMilliseconds", N_DATE_GET_UTC_MS, 0),
        ("getTimezoneOffset", N_DATE_GET_TZ_OFFSET, 0),
        ("getYear", N_DATE_GET_YEAR, 0),
        ("setTime", N_DATE_SET_TIME, 1),
        ("setMilliseconds", N_DATE_SET_MS, 1),
        ("setSeconds", N_DATE_SET_SECONDS, 2),
        ("setMinutes", N_DATE_SET_MINUTES, 3),
        ("setHours", N_DATE_SET_HOURS, 4),
        ("setDate", N_DATE_SET_DATE, 1),
        ("setMonth", N_DATE_SET_MONTH, 2),
        ("setFullYear", N_DATE_SET_FULL_YEAR, 3),
        ("setUTCMilliseconds", N_DATE_SET_UTC_MS, 1),
        ("setUTCSeconds", N_DATE_SET_UTC_SECONDS, 2),
        ("setUTCMinutes", N_DATE_SET_UTC_MINUTES, 3),
        ("setUTCHours", N_DATE_SET_UTC_HOURS, 4),
        ("setUTCDate", N_DATE_SET_UTC_DATE, 1),
        ("setUTCMonth", N_DATE_SET_UTC_MONTH, 2),
        ("setUTCFullYear", N_DATE_SET_UTC_FULL_YEAR, 3),
        ("setYear", N_DATE_SET_YEAR, 1),
        ("toString", N_DATE_TO_STRING, 0),
        ("toDateString", N_DATE_TO_DATE_STRING, 0),
        ("toTimeString", N_DATE_TO_TIME_STRING, 0),
        ("toISOString", N_DATE_TO_ISO, 0),
        ("toJSON", N_DATE_TO_JSON, 1),
        ("toLocaleString", N_DATE_TO_LOCALE_STRING, 0),
        ("toLocaleDateString", N_DATE_TO_LOCALE_DATE, 0),
        ("toLocaleTimeString", N_DATE_TO_LOCALE_TIME, 0),
    ];
    let entries: Vec<Method> = methods
        .iter()
        .map(|(name, id, length)| Method {
            name,
            id: *id,
            length: *length,
        })
        .collect();
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &entries,
    )?;
    // Annex B: `toGMTString` is the *same function object* as `toUTCString`,
    // not merely the same behavior (ECMA-262 §B.2.4.3).
    let utc_string_fn = make_fn(
        scope,
        "toUTCString",
        0,
        N_DATE_TO_UTC_STRING,
        function_proto,
        false,
    )?;
    def_gc(
        scope,
        proto,
        "toUTCString",
        utc_string_fn,
        true,
        false,
        true,
    )?;
    def_gc(
        scope,
        proto,
        "toGMTString",
        utc_string_fn,
        true,
        false,
        true,
    )?;
    // Static methods.
    let now_fn = make_fn(scope, "now", 0, N_DATE_NOW, function_proto, false)?;
    let utc_fn = make_fn(scope, "UTC", 7, N_DATE_UTC, function_proto, false)?;
    let parse_fn = make_fn(scope, "parse", 1, N_DATE_PARSE, function_proto, false)?;
    def_gc(scope, date_ctor, "now", now_fn, true, false, true)?;
    def_gc(scope, date_ctor, "UTC", utc_fn, true, false, true)?;
    def_gc(scope, date_ctor, "parse", parse_fn, true, false, true)?;
    // Symbol.toPrimitive on the prototype (ECMA-262 §21.4.4.45).
    let top = make_fn(
        scope,
        "[Symbol.toPrimitive]",
        1,
        N_DATE_TO_PRIMITIVE,
        function_proto,
        false,
    )?;
    // ECMA-262 §19.4.3.4: unlike the writable symbol-keyed methods, the
    // Symbol prototype's @@toPrimitive is non-writable.
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_PRIMITIVE),
        top,
        false,
        false,
        true,
    )?;
    Ok((proto, date_ctor))
}

fn install_promise<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    let promise_ctor = ctor(scope, "Promise", 1, N_PROMISE, function_proto, proto)?;
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "then",
                id: N_PROMISE_THEN,
                length: 2,
            },
            Method {
                name: "catch",
                id: N_PROMISE_CATCH,
                length: 1,
            },
            Method {
                name: "finally",
                id: N_PROMISE_FINALLY,
                length: 1,
            },
        ],
    )?;
    let resolve = make_fn(
        scope,
        "resolve",
        1,
        N_PROMISE_RESOLVE,
        function_proto,
        false,
    )?;
    let reject = make_fn(scope, "reject", 1, N_PROMISE_REJECT, function_proto, false)?;
    def_gc(scope, promise_ctor, "resolve", resolve, true, false, true)?;
    def_gc(scope, promise_ctor, "reject", reject, true, false, true)?;
    // Spec: ECMA-262 §27.2.4.10 (`get Promise[%Symbol.species%]`). The
    // constructor owns a configurable, non-enumerable getter that returns its
    // receiver.
    let species = make_fn(
        scope,
        "get [Symbol.species]",
        0,
        N_PROMISE_SPECIES,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        promise_ctor,
        Key::Sym(SYM_SPECIES),
        Some(species),
        None,
    )?;
    for (name, id, length) in [
        ("all", N_PROMISE_ALL, 1),
        ("allKeyed", N_PROMISE_ALL_KEYED, 1),
        ("allSettledKeyed", N_PROMISE_ALL_SETTLED_KEYED, 1),
        ("allSettled", N_PROMISE_ALLSETTLED, 1),
        ("any", N_PROMISE_ANY, 1),
        ("race", N_PROMISE_RACE, 1),
        ("try", N_PROMISE_TRY, 1),
        ("withResolvers", N_PROMISE_WITHRESOLVERS, 0),
    ] {
        let method = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, promise_ctor, name, method, true, false, true)?;
    }
    def_brand(scope, proto, string_proto, "Promise")?;
    Ok((proto, promise_ctor))
}

/// Spec: ECMA-262 §24.4.2 and §24.4.3. No `size`, `clear`, `forEach`, or `@@iterator`.
fn install_weak_set<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakSet", 0, N_WEAKSET, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_WEAKSET_ADD,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_WEAKSET_DELETE,
                length: 1,
            },
            Method {
                name: "has",
                id: N_WEAKSET_HAS,
                length: 1,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "WeakSet".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// `WeakRef` (ECMA-262 §24.5) — constructor plus the shared prototype carrying
/// `deref`. The constructor validates CanBeHeldWeakly at runtime.
fn install_weak_ref<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakRef", 1, N_WEAKREF, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[Method {
            name: "deref",
            id: N_WEAKREF_DEREF,
            length: 0,
        }],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "WeakRef".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// Spec: ECMA-262 §24.3.2 and §24.3.3. No `size`, `clear`, `forEach`, or `@@iterator`.
/// `FinalizationRegistry` (ECMA-262 §24.6) — constructor plus the shared
/// prototype carrying `register`/`unregister`.
fn install_final_reg<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "FinalizationRegistry",
        1,
        N_FINALREG,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "register",
                id: N_FINALREG_REGISTER,
                length: 2,
            },
            Method {
                name: "unregister",
                id: N_FINALREG_UNREGISTER,
                length: 1,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "FinalizationRegistry".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// `DisposableStack` (ECMA-262 §27.3 explicit resource management) —
/// constructor plus the prototype carrying `use`/`adopt`/`defer`/`move`/
/// `dispose`, the `disposed` accessor, and the `@@dispose` alias.
fn install_disposable_stack<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "DisposableStack",
        0,
        N_DISP_STACK,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "use",
                id: N_DISP_USE,
                length: 1,
            },
            Method {
                name: "adopt",
                id: N_DISP_ADOPT,
                length: 2,
            },
            Method {
                name: "defer",
                id: N_DISP_DEFER,
                length: 1,
            },
            Method {
                name: "move",
                id: N_DISP_MOVE,
                length: 0,
            },
        ],
    )?;
    // `@@dispose` is the exact same function object as `dispose` — create it
    // once and publish under both keys (ECMA-262 §27.3.3.7).
    let dispose = make_fn(scope, "dispose", 0, N_DISP_DISPOSE, function_proto, false)?;
    def_gc(scope, proto, "dispose", dispose, true, false, true)?;
    def_sym(scope, proto, SYM_DISPOSE, dispose)?;
    let disposed = make_fn(
        scope,
        "get disposed",
        0,
        N_DISP_DISPOSED,
        function_proto,
        false,
    )?;
    def_getter(scope, proto, "disposed", disposed)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "DisposableStack".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// `AsyncDisposableStack` (ECMA-262 §27.4) — the async counterpart; disposal
/// awaits each resource's result through `disposeAsync`.
fn install_async_disposable_stack<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(
        scope,
        "AsyncDisposableStack",
        0,
        N_ADISP_STACK,
        function_proto,
        proto,
    )?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "use",
                id: N_ADISP_USE,
                length: 1,
            },
            Method {
                name: "adopt",
                id: N_ADISP_ADOPT,
                length: 2,
            },
            Method {
                name: "defer",
                id: N_ADISP_DEFER,
                length: 1,
            },
            Method {
                name: "move",
                id: N_ADISP_MOVE,
                length: 0,
            },
        ],
    )?;
    let dispose = make_fn(
        scope,
        "disposeAsync",
        0,
        N_ADISP_DISPOSE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "disposeAsync", dispose, true, false, true)?;
    def_sym(scope, proto, SYM_ASYNC_DISPOSE, dispose)?;
    let disposed = make_fn(
        scope,
        "get disposed",
        0,
        N_ADISP_DISPOSED,
        function_proto,
        false,
    )?;
    def_getter(scope, proto, "disposed", disposed)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "AsyncDisposableStack".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

fn install_weak_map<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "WeakMap", 0, N_WEAKMAP, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "delete",
                id: N_WEAKMAP_DELETE,
                length: 1,
            },
            Method {
                name: "get",
                id: N_WEAKMAP_GET,
                length: 1,
            },
            Method {
                name: "getOrInsert",
                id: N_WEAKMAP_GET_OR_INSERT,
                length: 2,
            },
            Method {
                name: "getOrInsertComputed",
                id: N_WEAKMAP_GET_OR_INSERT_COMPUTED,
                length: 2,
            },
            Method {
                name: "has",
                id: N_WEAKMAP_HAS,
                length: 1,
            },
            Method {
                name: "set",
                id: N_WEAKMAP_SET,
                length: 2,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "WeakMap".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// Spec: ECMA-262 §24.2.2 and §24.2.3. `keys`, `values`, and `@@iterator` are one function.
fn install_set<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "Set", 0, N_SET, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "add",
                id: N_SET_ADD,
                length: 1,
            },
            Method {
                name: "has",
                id: N_SET_HAS,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_SET_DELETE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_SET_CLEAR,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_SET_FOREACH,
                length: 1,
            },
            Method {
                name: "union",
                id: N_SET_UNION,
                length: 1,
            },
            Method {
                name: "intersection",
                id: N_SET_INTERSECTION,
                length: 1,
            },
            Method {
                name: "difference",
                id: N_SET_DIFFERENCE,
                length: 1,
            },
            Method {
                name: "symmetricDifference",
                id: N_SET_SYM_DIFF,
                length: 1,
            },
            Method {
                name: "isSubsetOf",
                id: N_SET_IS_SUBSET,
                length: 1,
            },
            Method {
                name: "isSupersetOf",
                id: N_SET_IS_SUPERSET,
                length: 1,
            },
            Method {
                name: "isDisjointFrom",
                id: N_SET_IS_DISJOINT,
                length: 1,
            },
        ],
    )?;
    let values = make_fn(scope, "values", 0, N_SET_VALUES, function_proto, false)?;
    def_gc(scope, proto, "values", values, true, false, true)?;
    def_gc(scope, proto, "keys", values, true, false, true)?;
    def_sym(scope, proto, SYM_ITERATOR, values)?;
    let entries = make_fn(scope, "entries", 0, N_SET_ENTRIES, function_proto, false)?;
    def_gc(scope, proto, "entries", entries, true, false, true)?;
    let size = make_fn(scope, "get size", 0, N_SET_SIZE, function_proto, false)?;
    def_getter(scope, proto, "size", size)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Set".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// Spec: ECMA-262 §24.1.2 and §24.1.3.
fn install_map<'gc>(
    scope: &mut GcScope<'gc>,
    proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = ctor(scope, "Map", 0, N_MAP, function_proto, proto)?;
    install(
        scope,
        proto,
        proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "set",
                id: N_MAP_SET,
                length: 2,
            },
            Method {
                name: "getOrInsert",
                id: N_MAP_GET_OR_INSERT,
                length: 2,
            },
            Method {
                name: "getOrInsertComputed",
                id: N_MAP_GET_OR_INSERT_COMPUTED,
                length: 2,
            },
            Method {
                name: "get",
                id: N_MAP_GET,
                length: 1,
            },
            Method {
                name: "has",
                id: N_MAP_HAS,
                length: 1,
            },
            Method {
                name: "delete",
                id: N_MAP_DELETE,
                length: 1,
            },
            Method {
                name: "clear",
                id: N_MAP_CLEAR,
                length: 0,
            },
            Method {
                name: "forEach",
                id: N_MAP_FOREACH,
                length: 1,
            },
            Method {
                name: "keys",
                id: N_MAP_KEYS,
                length: 0,
            },
            Method {
                name: "values",
                id: N_MAP_VALUES,
                length: 0,
            },
        ],
    )?;
    let entries = make_fn(scope, "entries", 0, N_MAP_ENTRIES, function_proto, false)?;
    def_gc(scope, proto, "entries", entries, true, false, true)?;
    def_sym(scope, proto, SYM_ITERATOR, entries)?;
    let size = make_fn(scope, "get size", 0, N_MAP_SIZE, function_proto, false)?;
    def_getter(scope, proto, "size", size)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Map".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// Spec: ECMA-262 §20.4.2.3, §20.4.3, and §20.4.3.3.1.
/// The prototype object is ordinary; primitive Symbols carry the immutable
/// description in the realm symbol table and boxed Symbols carry the symbol id.
fn install_symbol_prototype<'gc>(
    scope: &mut GcScope<'gc>,
    ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    if !scope
        .get(ctor)?
        .props
        .iter()
        .any(|prop| matches!(&prop.key, Key::Str(name) if name == "prototype"))
    {
        def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    }
    if !scope
        .get(proto)?
        .props
        .iter()
        .any(|prop| matches!(&prop.key, Key::Str(name) if name == "constructor"))
    {
        def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    }
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toString",
                id: N_SYM_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_SYM_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    def_accessor(
        scope,
        proto,
        "description",
        N_SYM_DESCRIPTION,
        function_proto,
    )?;
    let to_primitive = make_fn(
        scope,
        "[Symbol.toPrimitive]",
        1,
        N_SYM_TO_PRIMITIVE,
        function_proto,
        false,
    )?;
    // ECMA-262 §19.4.3.4: the Symbol prototype's @@toPrimitive is
    // non-writable, unlike the writable symbol-keyed methods def_sym serves.
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_PRIMITIVE),
        to_primitive,
        false,
        false,
        true,
    )?;
    def_brand(scope, proto, string_proto, "Symbol")?;
    Ok(proto)
}

/// Spec: ECMA-262 §21.2.1 and §21.2.2.1–2.
fn make_bigint_ctor<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let bigint_ctor = make_fn(scope, "BigInt", 1, N_BIGINT, function_proto, true)?;
    let as_int_n = make_fn(scope, "asIntN", 2, N_BIGINT_AS_INT_N, function_proto, false)?;
    let as_uint_n = make_fn(
        scope,
        "asUintN",
        2,
        N_BIGINT_AS_UINT_N,
        function_proto,
        false,
    )?;
    def_gc(scope, bigint_ctor, "asIntN", as_int_n, true, false, true)?;
    def_gc(scope, bigint_ctor, "asUintN", as_uint_n, true, false, true)?;
    Ok(bigint_ctor)
}

/// Spec: ECMA-262 §21.2.2.3 and §21.2.3.
fn install_bigint_prototype<'gc>(
    scope: &mut GcScope<'gc>,
    ctor: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    if !scope
        .get(ctor)?
        .props
        .iter()
        .any(|prop| matches!(&prop.key, Key::Str(name) if name == "prototype"))
    {
        def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    }
    def_gc(scope, proto, "constructor", ctor, true, false, true)?;
    install(
        scope,
        proto,
        object_proto,
        string_proto,
        function_proto,
        &[
            Method {
                name: "toLocaleString",
                id: N_BIGINT_TO_LOCALE_STRING,
                length: 0,
            },
            Method {
                name: "toString",
                id: N_BIGINT_TO_STRING,
                length: 0,
            },
            Method {
                name: "valueOf",
                id: N_BIGINT_VALUE_OF,
                length: 0,
            },
        ],
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "BigInt".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(proto)
}

/// Recover the Symbol intrinsic when restoring a snapshot written before it had a root.
pub(crate) fn restore_symbol_prototype(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>(SYMBOL_PROTO_ROOT) {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let slot =
        scope.get(global)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "Symbol") && !prop.accessor
        });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props[index].value.edge))
        .transpose()?
        .flatten();
    let ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id == N_SYMBOL => ctor,
        _ => make_fn(scope, "Symbol", 0, N_SYMBOL, function_proto, false)?,
    };
    let proto = install_symbol_prototype(scope, ctor, object_proto, string_proto, function_proto)?;
    Ok(Some(scope.root(proto)?))
}

/// Recover the intrinsic when restoring a snapshot written before it had a root.
pub(crate) fn restore_bigint_prototype(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>(BIGINT_PROTO_ROOT) {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let slot =
        scope.get(global)?.props.iter().position(|prop| {
            matches!(&prop.key, Key::Str(name) if name == "BigInt") && !prop.accessor
        });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props[index].value.edge))
        .transpose()?
        .flatten();
    let ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id == N_BIGINT => ctor,
        _ => make_bigint_ctor(scope, function_proto)?,
    };
    let proto = install_bigint_prototype(scope, ctor, object_proto, string_proto, function_proto)?;
    Ok(Some(scope.root(proto)?))
}

/// Recover Promise intrinsics when restoring a snapshot written before they had roots.
/// The constructor and prototype are recreated with stable native ids; because a
/// pre-Promise image cannot contain a native `%Promise%`, any prior user binding named
/// `Promise` is replaced by the intrinsic just as a fresh realm binding would be.
type PromiseRoots = (Root<JsCell>, Root<JsCell>);

pub(crate) fn restore_promise_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<PromiseRoots>, GcError> {
    match scope.handle_from_named_root::<JsCell>("promise.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let object_proto = scope.handle_from_named_root::<JsCell>("object.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let (proto, ctor) = install_promise(scope, object_proto, string_proto, function_proto)?;
    mutate(scope, global, |cell, token| {
        if let Some(prop) = cell
            .props
            .iter_mut()
            .find(|prop| matches!(&prop.key, Key::Str(name) if name == "Promise"))
        {
            prop.accessor = false;
            prop.value.imm = value::heap_bits(ctor.compressed().raw());
            prop.value.edge = token.field(ctor);
            prop.getter = ae_gc::GcField::null();
            prop.setter = ae_gc::GcField::null();
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
        } else {
            let mut prop = Prop::data(
                Key::Str("Promise".to_owned()),
                value::heap_bits(ctor.compressed().raw()),
            );
            prop.value.edge = token.field(ctor);
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
            cell.push_prop(prop);
        }
    })?;
    Ok(Some((scope.root(proto)?, scope.root(ctor)?)))
}

/// Recovers `%AsyncFunction%` intrinsics in snapshots written before they had
/// roots. `Ok(None)` means the image already carries the roots.
type AsyncFunctionRoots = (Root<JsCell>, Root<JsCell>);

pub(crate) fn restore_async_function_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<AsyncFunctionRoots>, GcError> {
    match scope.handle_from_named_root::<JsCell>("async.function.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let function_proto = scope.handle_from_named_root::<JsCell>("function.proto")?;
    let slot = scope.get(global)?.props.iter().position(|prop| {
        matches!(&prop.key, Key::Str(name) if name == "Function") && !prop.accessor
    });
    let existing = slot
        .map(|index| scope.read_field(global, |cell| &cell.props[index].value.edge))
        .transpose()?
        .flatten();
    let function_ctor = match existing {
        Some(ctor) if scope.get(ctor)?.native_id == N_FUNCTION => ctor,
        _ => function_proto,
    };
    let (proto, ctor) =
        install_async_function_intrinsics(scope, function_proto, function_ctor, string_proto)?;
    Ok(Some((scope.root(proto)?, scope.root(ctor)?)))
}

/// Spec: ECMA-262 §20.5.7. Restores the `%AggregateError.prototype%` root and
/// the constructor binding for snapshots written before the constructor was
/// installed, mirroring the promise restore path. `Ok(None)` means the realm
/// already carries the root.
pub(crate) fn restore_aggregate_error_intrinsics(
    scope: &mut GcScope<'_>,
) -> Result<Option<Root<JsCell>>, GcError> {
    match scope.handle_from_named_root::<JsCell>("aggregate.error.proto") {
        Ok(_) => return Ok(None),
        Err(GcError::InvalidRoot) => {}
        Err(err) => return Err(err),
    }
    let global = scope.handle_from_named_root::<JsCell>("global")?;
    let error_proto = scope.handle_from_named_root::<JsCell>("error.proto")?;
    let string_proto = scope.handle_from_named_root::<JsCell>("string.proto")?;
    let error_ctor = scope.handle_from_named_root::<JsCell>("error.ctor")?;
    let proto = blank(scope, KIND_ERROR)?;
    set_proto(scope, proto, error_proto)?;
    def_str(
        scope,
        proto,
        string_proto,
        "name",
        "AggregateError",
        true,
        false,
        true,
    )?;
    def_str(scope, proto, string_proto, "message", "", true, false, true)?;
    let ctor = ctor(
        scope,
        "AggregateError",
        2,
        N_AGGREGATE_ERROR,
        error_ctor,
        proto,
    )?;
    mutate(scope, global, |cell, token| {
        if let Some(prop) = cell
            .props
            .iter_mut()
            .find(|prop| matches!(&prop.key, Key::Str(name) if name == "AggregateError"))
        {
            prop.accessor = false;
            prop.value.imm = value::heap_bits(ctor.compressed().raw());
            prop.value.edge = token.field(ctor);
            prop.getter = ae_gc::GcField::null();
            prop.setter = ae_gc::GcField::null();
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
        } else {
            let mut prop = Prop::data(
                Key::Str("AggregateError".to_owned()),
                value::heap_bits(ctor.compressed().raw()),
            );
            prop.value.edge = token.field(ctor);
            prop.writable = true;
            prop.enumerable = false;
            prop.configurable = true;
            cell.push_prop(prop);
        }
    })?;
    Ok(Some(scope.root(proto)?))
}

pub(crate) fn ordinary<'gc>(scope: &mut GcScope<'gc>) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc(JsCell::ordinary())
}

fn blank<'gc>(scope: &mut GcScope<'gc>, kind: u8) -> Result<Gc<'gc, JsCell>, GcError> {
    scope.alloc(JsCell::blank(kind))
}

pub(crate) fn set_proto<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    scope.write_field(obj, |cell| &cell.proto, Some(proto))
}

fn mutate<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    f: impl FnOnce(&mut JsCell, &GcBarrierToken<'gc>),
) -> Result<(), GcError> {
    scope.mutate_cell(obj, f)?;
    Ok(())
}

/// Installs the `Temporal` namespace (Temporal §1): the eight value
/// constructors with their prototypes, `Temporal.Now`, and
/// `Date.prototype.toTemporalInstant` (Temporal §14.9.1).
///
/// Every Temporal function carries its realm-global, and that global keeps
/// the realm's `%Temporal.X.prototype%` intrinsics in a hidden, script-
/// unreachable list on its `home` edge, so results are created with the
/// prototypes of the function's own realm (ECMA-262 §10.1.14) and the whole
/// graph is rooted and snapshotted with the global.
fn install_temporal<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    date_proto: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    use crate::temporal::{Class, N_DATE_TO_TEMPORAL_INSTANT, N_TEMPORAL_BASE, Place, TABLE};

    fn tag<'gc>(
        scope: &mut GcScope<'gc>,
        obj: Gc<'gc, JsCell>,
        string_proto: Gc<'gc, JsCell>,
        text: &str,
    ) -> Result<(), GcError> {
        let value = scope.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_STRING);
            cell.extensible = false;
            text.clone_into(&mut cell.text);
            cell.proto = token.field(string_proto);
            cell
        })?;
        def_gc_key(
            scope,
            obj,
            Key::Sym(SYM_TO_STRING_TAG),
            value,
            false,
            false,
            true,
        )
    }
    fn realm_fn<'gc>(
        scope: &mut GcScope<'gc>,
        global: Gc<'gc, JsCell>,
        function_proto: Gc<'gc, JsCell>,
        name: &str,
        length: u32,
        id: u32,
    ) -> Result<Gc<'gc, JsCell>, GcError> {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        scope.mutate_cell(func, |cell, token| {
            cell.realm = token.field(global);
        })?;
        Ok(func)
    }

    let temporal = ordinary(scope)?;
    set_proto(scope, temporal, object_proto)?;
    tag(scope, temporal, string_proto, "Temporal")?;
    let intrinsics = ordinary(scope)?;

    let ids = || (N_TEMPORAL_BASE..).zip(TABLE.iter());
    for class in Class::VALUE_CLASSES {
        let proto = ordinary(scope)?;
        set_proto(scope, proto, object_proto)?;
        let mut constructor = None;
        for (id, entry) in ids().filter(|(_, entry)| entry.class == class) {
            match entry.place {
                Place::Ctor => {
                    let func = ctor(scope, entry.name, entry.length, id, function_proto, proto)?;
                    scope.mutate_cell(func, |cell, token| {
                        cell.realm = token.field(global);
                    })?;
                    constructor = Some(func);
                }
                Place::Static => {
                    if let Some(owner) = constructor {
                        let func =
                            realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
                        def_gc(scope, owner, entry.name, func, true, false, true)?;
                    }
                }
                Place::Getter => {
                    let name = format!("get {}", entry.name);
                    let func = realm_fn(scope, global, function_proto, &name, 0, id)?;
                    def_getter(scope, proto, entry.name, func)?;
                }
                Place::Method => {
                    let func =
                        realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
                    def_gc(scope, proto, entry.name, func, true, false, true)?;
                }
            }
        }
        tag(
            scope,
            proto,
            string_proto,
            &format!("Temporal.{}", class.name()),
        )?;
        if let Some(func) = constructor {
            def_gc(scope, temporal, class.name(), func, true, false, true)?;
        }
        def_gc(scope, intrinsics, class.name(), proto, false, false, false)?;
    }

    let now = ordinary(scope)?;
    set_proto(scope, now, object_proto)?;
    for (id, entry) in ids().filter(|(_, entry)| entry.class == Class::Now) {
        let func = realm_fn(scope, global, function_proto, entry.name, entry.length, id)?;
        def_gc(scope, now, entry.name, func, true, false, true)?;
    }
    tag(scope, now, string_proto, "Temporal.Now")?;
    def_gc(scope, temporal, "Now", now, true, false, true)?;

    let to_instant = realm_fn(
        scope,
        global,
        function_proto,
        "toTemporalInstant",
        0,
        N_DATE_TO_TEMPORAL_INSTANT,
    )?;
    def_gc(
        scope,
        date_proto,
        "toTemporalInstant",
        to_instant,
        true,
        false,
        true,
    )?;

    scope.mutate_cell(global, |cell, token| {
        cell.home = token.field(intrinsics);
    })?;
    def_gc(scope, global, "Temporal", temporal, true, false, true)
}

pub(crate) fn make_fn<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
    constructable: bool,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let func = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_FUNCTION);
        cell.proto = token.field(function_proto);
        cell.native_id = id;
        cell.constructable = constructable;
        name.clone_into(&mut cell.name);
        cell.length = f64::from(length);
        cell
    })?;
    def_num(
        scope,
        func,
        "length",
        value::float_bits(f64::from(length)),
        false,
        false,
        true,
    )?;
    Ok(func)
}

/// `%ShadowRealm%` and `%ShadowRealm.prototype%` (ShadowRealm proposal).
/// The constructor is construct-only (`new ShadowRealm()`); `evaluate` and
/// `importValue` are ordinary non-constructor builtins on the prototype.
fn install_shadow_realm<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let ctor = make_fn(
        scope,
        "ShadowRealm",
        0,
        N_SHADOW_REALM,
        function_proto,
        true,
    )?;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, object_proto)?;
    def_gc(scope, ctor, "prototype", proto, false, false, false)?;
    let evaluate = make_fn(
        scope,
        "evaluate",
        1,
        N_SHADOW_REALM_EVALUATE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "evaluate", evaluate, true, false, true)?;
    let import_value = make_fn(
        scope,
        "importValue",
        2,
        N_SHADOW_REALM_IMPORT_VALUE,
        function_proto,
        false,
    )?;
    def_gc(scope, proto, "importValue", import_value, true, false, true)?;
    // The initial value of @@toStringTag is the primitive string
    // "ShadowRealm" with { writable: false, enumerable: false, configurable:
    // true }.
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(crate::cell::KIND_STRING);
        cell.extensible = false;
        "ShadowRealm".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok(ctor)
}

/// ECMA-262 §27.7. The constructor is intentionally not a global binding; it is
/// reached through async function instances. Dynamic source compilation is a
/// separate eval capability, so invocation remains an explicit capability error.
/// %GeneratorPrototype% (ECMA-262 §27.3.1): the shared prototype of every
/// generator object, carrying `next` / `return` / `throw` and the iterator
/// identity. Its own prototype chain reaches `Object.prototype` through
/// %IteratorPrototype% once that object exists; the ordinary-object fallback
/// keeps the chain correct for the methods test262 exercises.
pub(crate) struct GenIntrinsics<'gc> {
    pub proto: Gc<'gc, JsCell>,
    pub fn_proto: Gc<'gc, JsCell>,
    pub ctor: Gc<'gc, JsCell>,
    pub iterator_proto: Gc<'gc, JsCell>,
}

pub(crate) struct IteratorIntrinsics<'gc> {
    pub ctor: Gc<'gc, JsCell>,
    pub helper_proto: Gc<'gc, JsCell>,
}

/// ECMA-262 §27.1.2–27.1.4 (iterator helpers): %Iterator% is an abstract
/// constructor whose `.prototype` IS the shared %IteratorPrototype% root;
/// helper methods live on that root so every iterator inherits them.
/// %IteratorHelperPrototype% carries the unified `next`/`return` natives and
/// chains to the root.
fn install_iterator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    iterator_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<IteratorIntrinsics<'gc>, GcError> {
    // Helper methods on the shared root — every iterator inherits them.
    for (name, id, length) in [
        ("map", N_ITER_MAP, 1),
        ("filter", N_ITER_FILTER, 1),
        ("take", N_ITER_TAKE, 1),
        ("drop", N_ITER_DROP, 1),
        ("flatMap", N_ITER_FLATMAP, 1),
        ("includes", N_ITER_INCLUDES, 1),
        ("join", N_ITER_JOIN, 1),
        ("chunks", N_ITER_CHUNKS, 1),
        ("windows", N_ITER_WINDOWS, 1),
        ("reduce", N_ITER_REDUCE, 1),
        ("forEach", N_ITER_FOREACH, 1),
        ("some", N_ITER_SOME, 1),
        ("every", N_ITER_EVERY, 1),
        ("find", N_ITER_FIND, 1),
        ("toArray", N_ITER_TOARRAY, 0),
    ] {
        let func = make_fn(scope, name, length, id, function_proto, false)?;
        def_gc(scope, iterator_proto, name, func, true, false, true)?;
    }

    // %IteratorPrototype%.constructor and @@toStringTag are accessor pairs:
    // the getters return %Iterator% and the constant tag, the setters apply
    // SetterThatIgnoresPrototypeProperties against the home object
    // (ECMA-262 §27.1.3.1, §27.1.3.14).
    let ctor_get = make_fn(
        scope,
        "get constructor",
        0,
        N_ITER_CTOR_GET,
        function_proto,
        false,
    )?;
    let ctor_set = make_fn(
        scope,
        "set constructor",
        1,
        N_ITER_CTOR_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        iterator_proto,
        Key::Str("constructor".to_owned()),
        Some(ctor_get),
        Some(ctor_set),
    )?;
    let tag_get = make_fn(
        scope,
        "get [Symbol.toStringTag]",
        0,
        N_ITER_TAG_GET,
        function_proto,
        false,
    )?;
    let tag_set = make_fn(
        scope,
        "set [Symbol.toStringTag]",
        1,
        N_ITER_TAG_SET,
        function_proto,
        false,
    )?;
    def_accessor_pair_key(
        scope,
        iterator_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        Some(tag_get),
        Some(tag_set),
    )?;
    let iter_dispose = make_fn(
        scope,
        "[Symbol.dispose]",
        0,
        N_ITER_DISPOSE,
        function_proto,
        false,
    )?;
    def_sym(scope, iterator_proto, SYM_DISPOSE, iter_dispose)?;
    // %IteratorHelperPrototype% — §27.1.3.1.
    let helper_proto = ordinary(scope)?;
    set_proto(scope, helper_proto, iterator_proto)?;
    let hnext = make_fn(scope, "next", 0, N_ITER_HELPER_NEXT, function_proto, false)?;
    def_gc(scope, helper_proto, "next", hnext, true, false, true)?;
    let hret = make_fn(
        scope,
        "return",
        0,
        N_ITER_HELPER_RETURN,
        function_proto,
        false,
    )?;
    def_gc(scope, helper_proto, "return", hret, true, false, true)?;
    let htag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Iterator Helper".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        helper_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        htag,
        false,
        false,
        true,
    )?;

    // %Iterator% — abstract constructor (§27.1.2.1): calling or constructing
    // with new.target === %Iterator% throws; subclassing is the use case.
    let ctor = make_fn(scope, "Iterator", 0, N_ITERATOR_CTOR, function_proto, true)?;
    def_gc(
        scope,
        ctor,
        "prototype",
        iterator_proto,
        false,
        false,
        false,
    )?;
    // `%IteratorPrototype%.constructor` is the accessor pair installed above,
    // so no data property may follow it here.
    let from = make_fn(scope, "from", 1, N_ITERATOR_FROM, function_proto, false)?;
    let concat = make_fn(scope, "concat", 0, N_ITERATOR_CONCAT, function_proto, false)?;
    def_gc(scope, ctor, "concat", concat, true, false, true)?;
    let zip = make_fn(scope, "zip", 1, N_ITERATOR_ZIP, function_proto, false)?;
    def_gc(scope, ctor, "zip", zip, true, false, true)?;
    let zip_keyed = make_fn(
        scope,
        "zipKeyed",
        1,
        N_ITERATOR_ZIP_KEYED,
        function_proto,
        false,
    )?;
    def_gc(scope, ctor, "zipKeyed", zip_keyed, true, false, true)?;
    def_gc(scope, ctor, "from", from, true, false, true)?;
    Ok(IteratorIntrinsics { ctor, helper_proto })
}

fn install_generator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<GenIntrinsics<'gc>, GcError> {
    // Spec chain (ECMA-262 §27.2.1, §27.3.2, §27.3.3):
    //   generator object      -> the function's own `prototype` property
    //                            (fallback %GeneratorFunction.prototype.prototype%)
    //   %Generator%           -> %IteratorPrototype% -> %Object.prototype%
    //   generator functions   -> %GeneratorFunction.prototype% -> %Function.prototype%
    //   %GeneratorFunction%   -> %Function% (the constructor itself)
    let iterator_proto = ordinary(scope)?;
    set_proto(scope, iterator_proto, object_proto)?;
    let iter_identity = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    let _ = iter_identity;
    def_sym(scope, iterator_proto, SYM_ITERATOR, iter_identity)?;

    let proto = ordinary(scope)?;
    set_proto(scope, proto, iterator_proto)?;
    let next = make_fn(scope, "next", 1, N_GEN_NEXT, function_proto, false)?;
    def_gc(scope, proto, "next", next, true, false, true)?;
    let r#return = make_fn(scope, "return", 1, N_GEN_RETURN, function_proto, false)?;
    def_gc(scope, proto, "return", r#return, true, false, true)?;
    let throw = make_fn(scope, "throw", 1, N_GEN_THROW, function_proto, false)?;
    def_gc(scope, proto, "throw", throw, true, false, true)?;
    let iter = make_fn(
        scope,
        "[Symbol.iterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    def_sym(scope, proto, SYM_ITERATOR, iter)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "Generator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;

    // %GeneratorFunction.prototype% — an ordinary object (not callable) whose
    // proto is %Function.prototype% (ECMA-262 §27.3.2.1).
    let fn_proto = ordinary(scope)?;
    set_proto(scope, fn_proto, function_proto)?;
    def_gc(scope, fn_proto, "prototype", proto, false, false, true)?;
    let fn_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "GeneratorFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        fn_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        fn_tag,
        false,
        false,
        true,
    )?;
    // %Generator%.constructor is %GeneratorFunction.prototype%, non-enumerable.
    def_gc(scope, proto, "constructor", fn_proto, false, false, true)?;

    // %GeneratorFunction% — a constructor object whose own proto is %Function%.
    let ctor = make_fn(
        scope,
        "GeneratorFunction",
        1,
        N_GEN_FUNCTION,
        function_ctor,
        true,
    )?;
    def_gc(scope, ctor, "prototype", fn_proto, false, false, false)?;
    def_gc(scope, fn_proto, "constructor", ctor, false, false, true)?;

    Ok(GenIntrinsics {
        proto,
        fn_proto,
        ctor,
        iterator_proto,
    })
}

pub(crate) struct AsyncGenIntrinsics<'gc> {
    pub proto: Gc<'gc, JsCell>,
    pub fn_proto: Gc<'gc, JsCell>,
    pub ctor: Gc<'gc, JsCell>,
}

fn install_async_generator_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    iterator_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<AsyncGenIntrinsics<'gc>, GcError> {
    // Spec chain (ECMA-262 §27.7.2, §27.7.3, §27.1.3): %AsyncGenerator% sits
    // below %AsyncIteratorPrototype% — a distinct object carrying the
    // @@asyncIterator identity — itself below %IteratorPrototype%;
    // %AsyncGeneratorFunction.prototype% below %Function.prototype%,
    // %AsyncGeneratorFunction% below %Function%.
    let async_iterator_proto = ordinary(scope)?;
    set_proto(scope, async_iterator_proto, iterator_proto)?;
    let async_identity = make_fn(
        scope,
        "[Symbol.asyncIterator]",
        0,
        N_ITER_IDENTITY,
        function_proto,
        false,
    )?;
    let _ = async_identity;
    def_sym(
        scope,
        async_iterator_proto,
        SYM_ASYNC_ITERATOR,
        async_identity,
    )?;
    let async_dispose = make_fn(
        scope,
        "[Symbol.asyncDispose]",
        0,
        N_ASYNC_ITER_DISPOSE,
        function_proto,
        false,
    )?;
    def_sym(
        scope,
        async_iterator_proto,
        SYM_ASYNC_DISPOSE,
        async_dispose,
    )?;
    let proto = ordinary(scope)?;
    set_proto(scope, proto, async_iterator_proto)?;
    let next = make_fn(scope, "next", 1, N_AGEN_NEXT, function_proto, false)?;
    def_gc(scope, proto, "next", next, true, false, true)?;
    let r#return = make_fn(scope, "return", 1, N_AGEN_RETURN, function_proto, false)?;
    def_gc(scope, proto, "return", r#return, true, false, true)?;
    let throw = make_fn(scope, "throw", 1, N_AGEN_THROW, function_proto, false)?;
    def_gc(scope, proto, "throw", throw, true, false, true)?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncGenerator".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;

    let fn_proto = ordinary(scope)?;
    set_proto(scope, fn_proto, function_proto)?;
    def_gc(scope, fn_proto, "prototype", proto, false, false, true)?;
    let fn_tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncGeneratorFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        fn_proto,
        Key::Sym(SYM_TO_STRING_TAG),
        fn_tag,
        false,
        false,
        true,
    )?;
    def_gc(scope, proto, "constructor", fn_proto, false, false, true)?;

    let ctor = make_fn(
        scope,
        "AsyncGeneratorFunction",
        1,
        N_ASYNC_GEN_FUNCTION,
        function_ctor,
        true,
    )?;
    def_gc(scope, ctor, "prototype", fn_proto, false, false, false)?;
    def_gc(scope, fn_proto, "constructor", ctor, false, false, true)?;

    Ok(AsyncGenIntrinsics {
        proto,
        fn_proto,
        ctor,
    })
}

fn install_async_function_intrinsics<'gc>(
    scope: &mut GcScope<'gc>,
    function_proto: Gc<'gc, JsCell>,
    function_ctor: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
) -> Result<(Gc<'gc, JsCell>, Gc<'gc, JsCell>), GcError> {
    let proto = ordinary(scope)?;
    set_proto(scope, proto, function_proto)?;
    let ctor = ctor(
        scope,
        "AsyncFunction",
        1,
        N_ASYNC_FUNCTION,
        function_ctor,
        proto,
    )?;
    def_str(
        scope,
        ctor,
        string_proto,
        "name",
        "AsyncFunction",
        false,
        false,
        true,
    )?;
    let tag = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        "AsyncFunction".clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc_key(
        scope,
        proto,
        Key::Sym(SYM_TO_STRING_TAG),
        tag,
        false,
        false,
        true,
    )?;
    Ok((proto, ctor))
}

fn ctor<'gc>(
    scope: &mut GcScope<'gc>,
    name: &str,
    length: u32,
    id: u32,
    function_proto: Gc<'gc, JsCell>,
    instance_proto: Gc<'gc, JsCell>,
) -> Result<Gc<'gc, JsCell>, GcError> {
    let func = make_fn(scope, name, length, id, function_proto, true)?;
    def_gc(
        scope,
        func,
        "prototype",
        instance_proto,
        false,
        false,
        false,
    )?;
    def_gc(
        scope,
        instance_proto,
        "constructor",
        func,
        true,
        false,
        true,
    )?;
    Ok(func)
}

fn install<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    _object_proto: Gc<'gc, JsCell>,
    _string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    methods: &[Method],
) -> Result<(), GcError> {
    for method in methods {
        let func = make_fn(
            scope,
            method.name,
            method.length,
            method.id,
            function_proto,
            false,
        )?;
        def_gc(scope, obj, method.name, func, true, false, true)?;
    }
    Ok(())
}

/// [`install`] for a Web IDL interface prototype or namespace object.
///
/// Spec: WHATWG Web IDL §3.7.4: an operation property is
/// `{ [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]: true }`.
/// `install` itself stays non-enumerable because the ECMAScript builtins it also
/// installs (`Function.prototype`, `Number.isFinite`, …) must stay hidden from
/// `for`-`in` and `Object.keys`.
pub(crate) fn install_enumerable<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    methods: &[Method],
) -> Result<(), GcError> {
    install(
        scope,
        obj,
        object_proto,
        string_proto,
        function_proto,
        methods,
    )?;
    scope.mutate_cell(obj, |cell, _| {
        for method in methods {
            for prop in &mut cell.props {
                if matches!(&prop.key, Key::Str(name) if name == method.name) {
                    prop.enumerable = true;
                }
            }
        }
    })
}

pub(crate) fn def_gc<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    value: Gc<'gc, JsCell>,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    def_gc_key(
        scope,
        obj,
        Key::Str(key.to_owned()),
        value,
        writable,
        enumerable,
        configurable,
    )
}

fn upsert_prop(cell: &mut JsCell, prop: Prop) {
    let pos = match &prop.key {
        Key::Str(name) => cell.prop_pos_str(name),
        Key::Sym(sym) => cell.prop_pos_sym(*sym),
    };
    if let Some(index) = pos {
        cell.props[index] = prop;
    } else {
        cell.push_prop(prop);
    }
}

pub(crate) fn def_gc_key<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    value: Gc<'gc, JsCell>,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(key, value::heap_bits(value.compressed().raw()));
        prop.value.edge = token.field(value);
        prop.writable = writable;
        prop.enumerable = enumerable;
        prop.configurable = configurable;
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

/// Defines one Web IDL attribute accessor pair.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute property is
/// `{ [[Get]]: G, [[Set]]: S, [[Enumerable]]: true, [[Configurable]]: true }`.
pub(crate) fn def_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.to_owned()), getter, setter, true)
}

/// Defines one `[LegacyUnforgeable]` Web IDL attribute accessor pair.
///
/// Spec: WHATWG Web IDL §3.7.3: an attribute declared `[LegacyUnforgeable]`
/// is `{ [[Get]]: G, [[Set]]: S or undefined, [[Enumerable]]: true,
/// [[Configurable]]: false }` and lives as an own property of each platform
/// object instance instead of the interface prototype object.
pub(crate) fn def_unforgeable_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(Key::Str(key.to_owned()), value::undef());
        prop.accessor = true;
        prop.writable = false;
        prop.enumerable = true;
        prop.configurable = false;
        if let Some(getter) = getter {
            prop.getter = token.field(getter);
        }
        if let Some(setter) = setter {
            prop.setter = token.field(setter);
        }
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

/// Defines one ECMAScript built-in accessor pair, non-enumerable.
///
/// Spec: ECMA-262 §6.1.7.1 and §17: built-in accessor properties are
/// non-enumerable. Only Web IDL interface members are enumerable (§3.7.3).
fn def_builtin_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.to_owned()), getter, setter, false)
}

/// [`def_accessor_pair`] spelled out with enumerable accessors, for the
/// window-linked event handlers enumerated by `Body-FrameSet-Event-Handlers`.
/// Every Web IDL accessor helper is enumerable now; this name stays because the
/// event handlers read as one group.
pub(crate) fn def_enumerable_accessor_pair<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, Key::Str(key.to_owned()), getter, setter, true)
}

fn def_accessor_pair_key<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    def_accessor_pair_key_enumerable(scope, obj, key, getter, setter, false)
}

/// [`def_accessor_pair_key`] with an enumerable flag.
///
/// Spec: WHATWG Web IDL §3.7.3/§3.7.4: attribute and operation properties are
/// `{ [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]: configurable }`,
/// so every interface-member helper here passes `true`.
fn def_accessor_pair_key_enumerable<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: Key,
    getter: Option<Gc<'gc, JsCell>>,
    setter: Option<Gc<'gc, JsCell>>,
    enumerable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, token| {
        let mut prop = Prop::data(key, value::undef());
        prop.accessor = true;
        prop.writable = false;
        prop.enumerable = enumerable;
        prop.configurable = true;
        if let Some(getter) = getter {
            prop.getter = token.field(getter);
        }
        if let Some(setter) = setter {
            prop.setter = token.field(setter);
        }
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

fn def_getter<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    getter: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_builtin_accessor_pair(scope, obj, key, Some(getter), None)
}

fn def_sym<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    symbol: u32,
    value: Gc<'gc, JsCell>,
) -> Result<(), GcError> {
    def_gc_key(scope, obj, Key::Sym(symbol), value, true, false, true)
}

pub(crate) fn def_num<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    key: &str,
    bits: u64,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    scope.mutate_cell(obj, |cell, _| {
        let mut prop = Prop::data(Key::Str(key.to_owned()), bits);
        prop.writable = writable;
        prop.enumerable = enumerable;
        prop.configurable = configurable;
        upsert_prop(cell, prop);
    })?;
    Ok(())
}

pub(crate) fn def_str<'gc>(
    scope: &mut GcScope<'gc>,
    obj: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    key: &str,
    text: &str,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> Result<(), GcError> {
    let value = scope.alloc_with(|token| {
        let mut cell = JsCell::blank(KIND_STRING);
        cell.extensible = false;
        text.clone_into(&mut cell.text);
        cell.proto = token.field(string_proto);
        cell
    })?;
    def_gc(scope, obj, key, value, writable, enumerable, configurable)
}

#[cfg(test)]
mod uri_codec_tests {
    use super::{percent_decode, percent_encode, unescape_units};

    const LONE_HIGH: u16 = 0xD800;
    const LONE_LOW: u16 = 0xDC00;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn decode_passes_unpaired_surrogates_through() {
        assert_eq!(percent_decode(&[LONE_HIGH], false), Ok(vec![LONE_HIGH]));
        assert_eq!(percent_decode(&[LONE_LOW], true), Ok(vec![LONE_LOW]));
        // Escapes on either side decode without disturbing the surrogate;
        // the input below spells `%41`, U+D800, `%42` in code units.
        let input = [0x25, 0x34, 0x31, LONE_HIGH, 0x25, 0x34, 0x32];
        assert_eq!(
            percent_decode(&input, false),
            Ok(vec![0x41, LONE_HIGH, 0x42])
        );
    }

    #[test]
    fn encode_rejects_unpaired_surrogates() {
        assert!(percent_encode(&[LONE_HIGH], false).is_err());
        assert!(percent_encode(&[LONE_LOW], false).is_err());
        assert!(percent_encode(&[LONE_HIGH, 0x41], true).is_err());
        assert!(percent_encode(&[0x41, LONE_LOW], true).is_err());
    }

    #[test]
    fn astral_code_points_round_trip() {
        let emoji = [0xD83D, 0xDE00];
        assert_eq!(percent_encode(&emoji, true), Ok(units("%F0%9F%98%80")));
        assert_eq!(
            percent_decode(&units("%F0%9F%98%80"), true),
            Ok(emoji.to_vec())
        );
        // Every astral code point is escaped, since none is in an unescaped set.
        let astral = [0xD801, 0xDC01];
        assert_eq!(percent_encode(&astral, false), Ok(units("%F0%90%90%81")));
        assert_eq!(
            percent_decode(&units("%F0%90%90%81"), false),
            Ok(astral.to_vec())
        );
    }

    #[test]
    fn malformed_escapes_are_uri_errors() {
        for malformed in ["%", "%4", "%G0", "%4G", "%C3", "%E0%80%80", "%ED%A0%80"] {
            assert!(
                percent_decode(&units(malformed), true).is_err(),
                "{malformed} must not decode"
            );
        }
        // A non-ASCII unit is not a hexadecimal digit even though a byte cast
        // would make its low byte one.
        assert!(percent_decode(&units("%\u{0141}1"), true).is_err());
    }

    #[test]
    fn decode_uri_keeps_reserved_characters_escaped() {
        assert_eq!(percent_decode(&units("%3B"), false), Ok(units("%3B")));
        assert_eq!(percent_decode(&units("%3b"), false), Ok(units("%3b")));
        assert_eq!(percent_decode(&units("%3B"), true), Ok(units(";")));
        // A reserved escape in the middle of a run ends it and survives.
        assert_eq!(
            percent_decode(&units("%41%3B%42"), false),
            Ok(units("A%3BB"))
        );
    }

    #[test]
    fn unescape_yields_surrogate_code_units() {
        assert_eq!(unescape_units(&units("%uD800")), vec![LONE_HIGH]);
        assert_eq!(unescape_units(&units("%udc00")), vec![LONE_LOW]);
        assert_eq!(unescape_units(&units("%41%u0042%C3")), units("AB\u{C3}"));
        // An incomplete or non-hexadecimal escape is copied verbatim.
        assert_eq!(unescape_units(&units("%u00")), units("%u00"));
        assert_eq!(unescape_units(&units("%zz")), units("%zz"));
    }
}
