//! HTML media element state, tracks, cues, `MediaError`, and `TimeRanges`.
//!
//! Spec: WHATWG HTML §4.8.8 (`HTMLMediaElement`), §4.8.9 (`MediaError`),
//! §4.8.10 (`AudioTrack`, `AudioTrackList`), §4.8.11 (`VideoTrack`,
//! `VideoTrackList`), §4.8.12 (`TextTrack`, `TextTrackList`,
//! `TextTrackCue`, `TextTrackCueList`), §4.8.14 (`HTMLTrackElement`), and
//! §4.8.10.1 (`TimeRanges`), plus W3C `WebVTT` §6 (`VTTCue`).

use ae_gc::{Gc, GcError, GcScope};

use super::{Fail, Interp, PKey, Val, host};
use crate::cell::{JsCell, KIND_MEDIA_OBJECT};
use crate::native::{
    Method, apply_new_target, def_brand, def_constructible_interface, def_dom_accessor,
    def_dom_attribute, def_gc, def_interface, install_enumerable, ordinary, set_proto,
};

const HTML_NAMESPACE_URI: &str = "http://www.w3.org/1999/xhtml";

pub(crate) const N_MEDIA_TIME_RANGES_LENGTH: u32 = 5600;
pub(crate) const N_MEDIA_TIME_RANGES_START: u32 = 5601;
pub(crate) const N_MEDIA_TIME_RANGES_END: u32 = 5602;
pub(crate) const N_MEDIA_MEDIA_ERROR_CODE: u32 = 5603;
pub(crate) const N_MEDIA_MEDIA_ERROR_MESSAGE: u32 = 5604;
pub(crate) const N_MEDIA_ELEMENT_BUFFERED: u32 = 5605;
pub(crate) const N_MEDIA_ELEMENT_LOAD: u32 = 5606;
pub(crate) const N_MEDIA_ELEMENT_CAN_PLAY_TYPE: u32 = 5607;
pub(crate) const N_MEDIA_ELEMENT_FAST_SEEK: u32 = 5608;
pub(crate) const N_MEDIA_ELEMENT_START_DATE: u32 = 5609;
pub(crate) const N_MEDIA_ELEMENT_PLAYED: u32 = 5610;
pub(crate) const N_MEDIA_ELEMENT_SEEKABLE: u32 = 5611;
pub(crate) const N_MEDIA_ELEMENT_PLAY: u32 = 5612;
pub(crate) const N_MEDIA_ELEMENT_PAUSE: u32 = 5613;
pub(crate) const N_MEDIA_ELEMENT_AUDIO_TRACKS: u32 = 5614;
pub(crate) const N_MEDIA_ELEMENT_VIDEO_TRACKS: u32 = 5615;
pub(crate) const N_MEDIA_ELEMENT_TEXT_TRACKS: u32 = 5616;
pub(crate) const N_MEDIA_ELEMENT_ADD_TEXT_TRACK: u32 = 5617;
pub(crate) const N_MEDIA_TRACK_ELEMENT_READY_STATE: u32 = 5618;
pub(crate) const N_MEDIA_TRACK_ELEMENT_TRACK: u32 = 5619;
pub(crate) const N_MEDIA_TRACK_LIST_LENGTH: u32 = 5620;
pub(crate) const N_MEDIA_TRACK_LIST_GET_BY_ID: u32 = 5621;
pub(crate) const N_MEDIA_VIDEO_TRACK_LIST_SELECTED_INDEX: u32 = 5622;
pub(crate) const N_MEDIA_TRACK_LIST_ONCHANGE: u32 = 5623;
pub(crate) const N_MEDIA_TRACK_LIST_ONCHANGE_SET: u32 = 5624;
pub(crate) const N_MEDIA_TRACK_LIST_ONADDTRACK: u32 = 5625;
pub(crate) const N_MEDIA_TRACK_LIST_ONADDTRACK_SET: u32 = 5626;
pub(crate) const N_MEDIA_TRACK_LIST_ONREMOVETRACK: u32 = 5627;
pub(crate) const N_MEDIA_TRACK_LIST_ONREMOVETRACK_SET: u32 = 5628;
pub(crate) const N_MEDIA_TRACK_KIND: u32 = 5629;
pub(crate) const N_MEDIA_TRACK_LABEL: u32 = 5630;
pub(crate) const N_MEDIA_TRACK_LANGUAGE: u32 = 5631;
pub(crate) const N_MEDIA_TRACK_ID: u32 = 5632;
pub(crate) const N_MEDIA_TRACK_ENABLED: u32 = 5633;
pub(crate) const N_MEDIA_TRACK_ENABLED_SET: u32 = 5634;
pub(crate) const N_MEDIA_TRACK_SELECTED: u32 = 5635;
pub(crate) const N_MEDIA_TRACK_SELECTED_SET: u32 = 5636;
pub(crate) const N_MEDIA_TEXT_TRACK_MODE: u32 = 5637;
pub(crate) const N_MEDIA_TEXT_TRACK_MODE_SET: u32 = 5638;
pub(crate) const N_MEDIA_TEXT_TRACK_IN_BAND: u32 = 5639;
pub(crate) const N_MEDIA_TEXT_TRACK_CUES: u32 = 5640;
pub(crate) const N_MEDIA_TEXT_TRACK_ACTIVE_CUES: u32 = 5641;
pub(crate) const N_MEDIA_TEXT_TRACK_ADD_CUE: u32 = 5642;
pub(crate) const N_MEDIA_TEXT_TRACK_REMOVE_CUE: u32 = 5643;
pub(crate) const N_MEDIA_TEXT_TRACK_ONCUECHANGE: u32 = 5644;
pub(crate) const N_MEDIA_TEXT_TRACK_ONCUECHANGE_SET: u32 = 5645;
pub(crate) const N_MEDIA_CUE_LIST_LENGTH: u32 = 5646;
pub(crate) const N_MEDIA_CUE_LIST_GET_BY_ID: u32 = 5647;
pub(crate) const N_MEDIA_CUE_TRACK: u32 = 5648;
pub(crate) const N_MEDIA_CUE_ID: u32 = 5649;
pub(crate) const N_MEDIA_CUE_ID_SET: u32 = 5650;
pub(crate) const N_MEDIA_CUE_START: u32 = 5651;
pub(crate) const N_MEDIA_CUE_START_SET: u32 = 5652;
pub(crate) const N_MEDIA_CUE_END: u32 = 5653;
pub(crate) const N_MEDIA_CUE_END_SET: u32 = 5654;
pub(crate) const N_MEDIA_CUE_PAUSE_ON_EXIT: u32 = 5655;
pub(crate) const N_MEDIA_CUE_PAUSE_ON_EXIT_SET: u32 = 5656;
pub(crate) const N_MEDIA_CUE_ONENTER: u32 = 5657;
pub(crate) const N_MEDIA_CUE_ONENTER_SET: u32 = 5658;
pub(crate) const N_MEDIA_CUE_ONEXIT: u32 = 5659;
pub(crate) const N_MEDIA_CUE_ONEXIT_SET: u32 = 5660;
pub(crate) const N_MEDIA_VTT_CUE_CTOR: u32 = 5661;
pub(crate) const N_MEDIA_VTT_REGION: u32 = 5662;
pub(crate) const N_MEDIA_VTT_REGION_SET: u32 = 5663;
pub(crate) const N_MEDIA_VTT_VERTICAL: u32 = 5664;
pub(crate) const N_MEDIA_VTT_VERTICAL_SET: u32 = 5665;
pub(crate) const N_MEDIA_VTT_SNAP: u32 = 5666;
pub(crate) const N_MEDIA_VTT_SNAP_SET: u32 = 5667;
pub(crate) const N_MEDIA_VTT_LINE: u32 = 5668;
pub(crate) const N_MEDIA_VTT_LINE_SET: u32 = 5669;
pub(crate) const N_MEDIA_VTT_LINE_ALIGN: u32 = 5670;
pub(crate) const N_MEDIA_VTT_LINE_ALIGN_SET: u32 = 5671;
pub(crate) const N_MEDIA_VTT_POSITION: u32 = 5672;
pub(crate) const N_MEDIA_VTT_POSITION_SET: u32 = 5673;
pub(crate) const N_MEDIA_VTT_POSITION_ALIGN: u32 = 5674;
pub(crate) const N_MEDIA_VTT_POSITION_ALIGN_SET: u32 = 5675;
pub(crate) const N_MEDIA_VTT_SIZE: u32 = 5676;
pub(crate) const N_MEDIA_VTT_SIZE_SET: u32 = 5677;
pub(crate) const N_MEDIA_VTT_ALIGN: u32 = 5678;
pub(crate) const N_MEDIA_VTT_ALIGN_SET: u32 = 5679;
pub(crate) const N_MEDIA_VTT_TEXT: u32 = 5680;
pub(crate) const N_MEDIA_VTT_TEXT_SET: u32 = 5681;
pub(crate) const N_MEDIA_VTT_GET_CUE_HTML: u32 = 5682;

const KEY_TIME_RANGES: &str = "media.timeRanges.proto";
const KEY_MEDIA_ERROR: &str = "media.mediaError.proto";
const KEY_AUDIO_TRACK: &str = "media.audioTrack.proto";
const KEY_AUDIO_TRACK_LIST: &str = "media.audioTrackList.proto";
const KEY_VIDEO_TRACK: &str = "media.videoTrack.proto";
const KEY_VIDEO_TRACK_LIST: &str = "media.videoTrackList.proto";
const KEY_TEXT_TRACK: &str = "media.textTrack.proto";
const KEY_TEXT_TRACK_LIST: &str = "media.textTrackList.proto";
const KEY_TEXT_TRACK_CUE: &str = "media.textTrackCue.proto";
const KEY_TEXT_TRACK_CUE_LIST: &str = "media.textTrackCueList.proto";
const KEY_VTT_CUE: &str = "media.vttCue.proto";
const MEDIA_ERR_SRC_NOT_SUPPORTED: f64 = 4.0;
const NO_SUPPORTED_SOURCES: &str = "The element has no supported sources.";

/// Whether `id` belongs to this media extension module.
pub(crate) fn owns(id: u32) -> bool {
    (N_MEDIA_TIME_RANGES_LENGTH..=N_MEDIA_VTT_GET_CUE_HTML).contains(&id)
}

/// Dispatches the media-extension native calls.
pub(crate) fn call<'gc>(
    vm: &mut Interp<'gc>,
    id: u32,
    this: Val<'gc>,
    args: &[Val<'gc>],
    new_target: Val<'gc>,
    construct: bool,
) -> Result<Val<'gc>, Fail<'gc>> {
    let arg = |index: usize| args.get(index).copied().unwrap_or_else(Val::undef);
    match id {
        N_MEDIA_TIME_RANGES_LENGTH => vm.time_ranges_length(this),
        N_MEDIA_TIME_RANGES_START => vm.time_ranges_bound(this, arg(0), true),
        N_MEDIA_TIME_RANGES_END => vm.time_ranges_bound(this, arg(0), false),
        N_MEDIA_MEDIA_ERROR_CODE => vm.media_error_string(this, "\0code"),
        N_MEDIA_MEDIA_ERROR_MESSAGE => vm.media_error_message(this),
        N_MEDIA_ELEMENT_BUFFERED => vm.media_time_ranges_prop(this, "buffered"),
        N_MEDIA_ELEMENT_LOAD => vm.media_element_load(this),
        N_MEDIA_ELEMENT_CAN_PLAY_TYPE => vm.media_element_can_play_type(this, arg(0)),
        N_MEDIA_ELEMENT_FAST_SEEK => vm.media_element_fast_seek(this, arg(0)),
        N_MEDIA_ELEMENT_START_DATE => vm.media_element_start_date(this),
        N_MEDIA_ELEMENT_PLAYED => vm.media_time_ranges_prop(this, "played"),
        N_MEDIA_ELEMENT_SEEKABLE => vm.media_time_ranges_prop(this, "seekable"),
        N_MEDIA_ELEMENT_PLAY => vm.media_element_play(this),
        N_MEDIA_ELEMENT_PAUSE => vm.media_element_pause(this),
        N_MEDIA_ELEMENT_AUDIO_TRACKS => vm.media_track_list_prop(this, "audioTracks"),
        N_MEDIA_ELEMENT_VIDEO_TRACKS => vm.media_track_list_prop(this, "videoTracks"),
        N_MEDIA_ELEMENT_TEXT_TRACKS => vm.media_track_list_prop(this, "textTracks"),
        N_MEDIA_ELEMENT_ADD_TEXT_TRACK => vm.media_element_add_text_track(this, args),
        N_MEDIA_TRACK_ELEMENT_READY_STATE => vm.media_track_element_ready_state(this),
        N_MEDIA_TRACK_ELEMENT_TRACK => vm.media_track_element_track(this),
        N_MEDIA_TRACK_LIST_LENGTH => vm.track_list_length(this),
        N_MEDIA_TRACK_LIST_GET_BY_ID => vm.track_list_get_by_id(this, arg(0)),
        N_MEDIA_VIDEO_TRACK_LIST_SELECTED_INDEX => vm.video_track_list_selected_index(this),
        N_MEDIA_TRACK_LIST_ONCHANGE => vm.media_handler_get(this, "\0onchange"),
        N_MEDIA_TRACK_LIST_ONCHANGE_SET => vm.media_handler_set(this, "\0onchange", arg(0)),
        N_MEDIA_TRACK_LIST_ONADDTRACK => vm.media_handler_get(this, "\0onaddtrack"),
        N_MEDIA_TRACK_LIST_ONADDTRACK_SET => vm.media_handler_set(this, "\0onaddtrack", arg(0)),
        N_MEDIA_TRACK_LIST_ONREMOVETRACK => vm.media_handler_get(this, "\0onremovetrack"),
        N_MEDIA_TRACK_LIST_ONREMOVETRACK_SET => {
            vm.media_handler_set(this, "\0onremovetrack", arg(0))
        }
        N_MEDIA_TRACK_KIND => vm.track_string_prop(this, "\0kind"),
        N_MEDIA_TRACK_LABEL => vm.track_string_prop(this, "\0label"),
        N_MEDIA_TRACK_LANGUAGE => vm.track_string_prop(this, "\0language"),
        N_MEDIA_TRACK_ID => vm.track_string_prop(this, "\0id"),
        N_MEDIA_TRACK_ENABLED => vm.track_bool_prop(this, "\0enabled"),
        N_MEDIA_TRACK_ENABLED_SET => vm.track_set_bool_prop(this, "\0enabled", arg(0)),
        N_MEDIA_TRACK_SELECTED => vm.track_bool_prop(this, "\0selected"),
        N_MEDIA_TRACK_SELECTED_SET => vm.track_set_bool_prop(this, "\0selected", arg(0)),
        N_MEDIA_TEXT_TRACK_MODE => vm.track_string_prop(this, "\0mode"),
        N_MEDIA_TEXT_TRACK_MODE_SET => vm.text_track_set_mode(this, arg(0)),
        N_MEDIA_TEXT_TRACK_IN_BAND => vm.track_string_prop(this, "\0inBand"),
        N_MEDIA_TEXT_TRACK_CUES => vm.text_track_cues(this),
        N_MEDIA_TEXT_TRACK_ACTIVE_CUES => vm.text_track_active_cues(this),
        N_MEDIA_TEXT_TRACK_ADD_CUE => vm.text_track_add_cue(this, arg(0)),
        N_MEDIA_TEXT_TRACK_REMOVE_CUE => vm.text_track_remove_cue(this, arg(0)),
        N_MEDIA_TEXT_TRACK_ONCUECHANGE => vm.media_handler_get(this, "\0oncuechange"),
        N_MEDIA_TEXT_TRACK_ONCUECHANGE_SET => vm.media_handler_set(this, "\0oncuechange", arg(0)),
        N_MEDIA_CUE_LIST_LENGTH => vm.cue_list_length(this),
        N_MEDIA_CUE_LIST_GET_BY_ID => vm.cue_list_get_by_id(this, arg(0)),
        N_MEDIA_CUE_TRACK => vm.cue_track(this),
        N_MEDIA_CUE_ID => vm.cue_string_prop(this, "\0id"),
        N_MEDIA_CUE_ID_SET => vm.cue_set_string_prop(this, "\0id", arg(0)),
        N_MEDIA_CUE_START => vm.cue_number_prop(this, "\0startTime"),
        N_MEDIA_CUE_START_SET => vm.cue_set_number_prop(this, "\0startTime", arg(0), false),
        N_MEDIA_CUE_END => vm.cue_number_prop(this, "\0endTime"),
        N_MEDIA_CUE_END_SET => vm.cue_set_number_prop(this, "\0endTime", arg(0), true),
        N_MEDIA_CUE_PAUSE_ON_EXIT => vm.cue_bool_prop(this, "\0pauseOnExit"),
        N_MEDIA_CUE_PAUSE_ON_EXIT_SET => vm.cue_set_bool_prop(this, "\0pauseOnExit", arg(0)),
        N_MEDIA_CUE_ONENTER => vm.media_handler_get(this, "\0onenter"),
        N_MEDIA_CUE_ONENTER_SET => vm.media_handler_set(this, "\0onenter", arg(0)),
        N_MEDIA_CUE_ONEXIT => vm.media_handler_get(this, "\0onexit"),
        N_MEDIA_CUE_ONEXIT_SET => vm.media_handler_set(this, "\0onexit", arg(0)),
        N_MEDIA_VTT_CUE_CTOR => vm.vtt_cue_constructor(args, new_target, construct),
        N_MEDIA_VTT_REGION => vm.media_hidden_get(this, "VTTCue", "\0region", Val::null()),
        N_MEDIA_VTT_REGION_SET => vm.media_hidden_set(this, "VTTCue", "\0region", arg(0)),
        N_MEDIA_VTT_VERTICAL => vm.media_hidden_string(this, "VTTCue", "\0vertical", ""),
        N_MEDIA_VTT_VERTICAL_SET => vm.vtt_set_enum(this, "\0vertical", arg(0), &["", "rl", "lr"]),
        N_MEDIA_VTT_SNAP => vm.media_hidden_bool(this, "VTTCue", "\0snapToLines", true),
        N_MEDIA_VTT_SNAP_SET => vm.vtt_set_bool(this, "\0snapToLines", arg(0)),
        N_MEDIA_VTT_LINE => vm.media_hidden_get(this, "VTTCue", "\0line", Val::number(0.0)),
        N_MEDIA_VTT_LINE_SET => vm.vtt_set_line_position(this, "\0line", arg(0)),
        N_MEDIA_VTT_LINE_ALIGN => vm.media_hidden_string(this, "VTTCue", "\0lineAlign", "start"),
        N_MEDIA_VTT_LINE_ALIGN_SET => {
            vm.vtt_set_enum(this, "\0lineAlign", arg(0), &["start", "center", "end"])
        }
        N_MEDIA_VTT_POSITION => vm.media_hidden_get(this, "VTTCue", "\0position", Val::number(0.0)),
        N_MEDIA_VTT_POSITION_SET => vm.vtt_set_line_position(this, "\0position", arg(0)),
        N_MEDIA_VTT_POSITION_ALIGN => {
            vm.media_hidden_string(this, "VTTCue", "\0positionAlign", "center")
        }
        N_MEDIA_VTT_POSITION_ALIGN_SET => vm.vtt_set_enum(
            this,
            "\0positionAlign",
            arg(0),
            &["line-left", "center", "line-right", "auto"],
        ),
        N_MEDIA_VTT_SIZE => vm.media_hidden_number(this, "VTTCue", "\0size", 100.0),
        N_MEDIA_VTT_SIZE_SET => vm.vtt_set_size(arg(0), this),
        N_MEDIA_VTT_ALIGN => vm.media_hidden_string(this, "VTTCue", "\0align", "center"),
        N_MEDIA_VTT_ALIGN_SET => vm.vtt_set_enum(
            this,
            "\0align",
            arg(0),
            &["start", "center", "end", "left", "right"],
        ),
        N_MEDIA_VTT_TEXT => vm.media_hidden_string(this, "VTTCue", "\0text", ""),
        N_MEDIA_VTT_TEXT_SET => vm.media_hidden_set(this, "VTTCue", "\0text", arg(0)),
        N_MEDIA_VTT_GET_CUE_HTML => vm.vtt_get_cue_as_html(this),
        _ => Err(host("unknown media extension native id")),
    }
}

struct MediaSpec<'a> {
    name: &'a str,
    key: &'a str,
    event_target: bool,
    attrs: &'a [(&'a str, u32, Option<u32>)],
    methods: &'a [Method],
    constants: &'a [(&'a str, f64)],
}

/// Installs the media interfaces and adds the remaining `HTMLMediaElement` and
/// `HTMLTrackElement` members.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install<'gc>(
    scope: &mut GcScope<'gc>,
    global: Gc<'gc, JsCell>,
    cache: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    event_target_proto: Gc<'gc, JsCell>,
    event_target_ctor: Gc<'gc, JsCell>,
    media_proto: Option<Gc<'gc, JsCell>>,
    track_proto: Option<Gc<'gc, JsCell>>,
) -> Result<(), GcError> {
    if let Some(proto) = media_proto {
        install_enumerable(
            scope,
            proto,
            object_proto,
            string_proto,
            function_proto,
            &[
                Method {
                    name: "load",
                    id: N_MEDIA_ELEMENT_LOAD,
                    length: 0,
                },
                Method {
                    name: "canPlayType",
                    id: N_MEDIA_ELEMENT_CAN_PLAY_TYPE,
                    length: 1,
                },
                Method {
                    name: "fastSeek",
                    id: N_MEDIA_ELEMENT_FAST_SEEK,
                    length: 1,
                },
                Method {
                    name: "getStartDate",
                    id: N_MEDIA_ELEMENT_START_DATE,
                    length: 0,
                },
                Method {
                    name: "play",
                    id: N_MEDIA_ELEMENT_PLAY,
                    length: 0,
                },
                Method {
                    name: "pause",
                    id: N_MEDIA_ELEMENT_PAUSE,
                    length: 0,
                },
                Method {
                    name: "addTextTrack",
                    id: N_MEDIA_ELEMENT_ADD_TEXT_TRACK,
                    length: 1,
                },
            ],
        )?;
        for (key, id) in [
            ("buffered", N_MEDIA_ELEMENT_BUFFERED),
            ("played", N_MEDIA_ELEMENT_PLAYED),
            ("seekable", N_MEDIA_ELEMENT_SEEKABLE),
            ("audioTracks", N_MEDIA_ELEMENT_AUDIO_TRACKS),
            ("videoTracks", N_MEDIA_ELEMENT_VIDEO_TRACKS),
            ("textTracks", N_MEDIA_ELEMENT_TEXT_TRACKS),
        ] {
            def_dom_attribute(scope, proto, key, id, function_proto)?;
        }
    }
    if let Some(proto) = track_proto {
        for (key, id) in [
            ("readyState", N_MEDIA_TRACK_ELEMENT_READY_STATE),
            ("track", N_MEDIA_TRACK_ELEMENT_TRACK),
        ] {
            def_dom_attribute(scope, proto, key, id, function_proto)?;
        }
    }

    let specs = [
        MediaSpec {
            name: "TimeRanges",
            key: KEY_TIME_RANGES,
            event_target: false,
            attrs: &[("length", N_MEDIA_TIME_RANGES_LENGTH, None)],
            methods: &[
                Method {
                    name: "start",
                    id: N_MEDIA_TIME_RANGES_START,
                    length: 1,
                },
                Method {
                    name: "end",
                    id: N_MEDIA_TIME_RANGES_END,
                    length: 1,
                },
            ],
            constants: &[],
        },
        MediaSpec {
            name: "MediaError",
            key: KEY_MEDIA_ERROR,
            event_target: false,
            attrs: &[
                ("code", N_MEDIA_MEDIA_ERROR_CODE, None),
                ("message", N_MEDIA_MEDIA_ERROR_MESSAGE, None),
            ],
            methods: &[],
            constants: &[
                ("MEDIA_ERR_ABORTED", 1.0),
                ("MEDIA_ERR_NETWORK", 2.0),
                ("MEDIA_ERR_DECODE", 3.0),
                ("MEDIA_ERR_SRC_NOT_SUPPORTED", MEDIA_ERR_SRC_NOT_SUPPORTED),
            ],
        },
        MediaSpec {
            name: "AudioTrack",
            key: KEY_AUDIO_TRACK,
            event_target: false,
            attrs: &[
                ("id", N_MEDIA_TRACK_ID, None),
                ("kind", N_MEDIA_TRACK_KIND, None),
                ("label", N_MEDIA_TRACK_LABEL, None),
                ("language", N_MEDIA_TRACK_LANGUAGE, None),
                (
                    "enabled",
                    N_MEDIA_TRACK_ENABLED,
                    Some(N_MEDIA_TRACK_ENABLED_SET),
                ),
            ],
            methods: &[],
            constants: &[],
        },
        MediaSpec {
            name: "AudioTrackList",
            key: KEY_AUDIO_TRACK_LIST,
            event_target: true,
            attrs: &[
                ("length", N_MEDIA_TRACK_LIST_LENGTH, None),
                (
                    "onchange",
                    N_MEDIA_TRACK_LIST_ONCHANGE,
                    Some(N_MEDIA_TRACK_LIST_ONCHANGE_SET),
                ),
                (
                    "onaddtrack",
                    N_MEDIA_TRACK_LIST_ONADDTRACK,
                    Some(N_MEDIA_TRACK_LIST_ONADDTRACK_SET),
                ),
                (
                    "onremovetrack",
                    N_MEDIA_TRACK_LIST_ONREMOVETRACK,
                    Some(N_MEDIA_TRACK_LIST_ONREMOVETRACK_SET),
                ),
            ],
            methods: &[Method {
                name: "getTrackById",
                id: N_MEDIA_TRACK_LIST_GET_BY_ID,
                length: 1,
            }],
            constants: &[],
        },
        MediaSpec {
            name: "VideoTrack",
            key: KEY_VIDEO_TRACK,
            event_target: false,
            attrs: &[
                ("id", N_MEDIA_TRACK_ID, None),
                ("kind", N_MEDIA_TRACK_KIND, None),
                ("label", N_MEDIA_TRACK_LABEL, None),
                ("language", N_MEDIA_TRACK_LANGUAGE, None),
                (
                    "selected",
                    N_MEDIA_TRACK_SELECTED,
                    Some(N_MEDIA_TRACK_SELECTED_SET),
                ),
            ],
            methods: &[],
            constants: &[],
        },
        MediaSpec {
            name: "VideoTrackList",
            key: KEY_VIDEO_TRACK_LIST,
            event_target: true,
            attrs: &[
                ("length", N_MEDIA_TRACK_LIST_LENGTH, None),
                (
                    "selectedIndex",
                    N_MEDIA_VIDEO_TRACK_LIST_SELECTED_INDEX,
                    None,
                ),
                (
                    "onchange",
                    N_MEDIA_TRACK_LIST_ONCHANGE,
                    Some(N_MEDIA_TRACK_LIST_ONCHANGE_SET),
                ),
                (
                    "onaddtrack",
                    N_MEDIA_TRACK_LIST_ONADDTRACK,
                    Some(N_MEDIA_TRACK_LIST_ONADDTRACK_SET),
                ),
                (
                    "onremovetrack",
                    N_MEDIA_TRACK_LIST_ONREMOVETRACK,
                    Some(N_MEDIA_TRACK_LIST_ONREMOVETRACK_SET),
                ),
            ],
            methods: &[Method {
                name: "getTrackById",
                id: N_MEDIA_TRACK_LIST_GET_BY_ID,
                length: 1,
            }],
            constants: &[],
        },
        MediaSpec {
            name: "TextTrack",
            key: KEY_TEXT_TRACK,
            event_target: true,
            attrs: &[
                ("kind", N_MEDIA_TRACK_KIND, None),
                ("label", N_MEDIA_TRACK_LABEL, None),
                ("language", N_MEDIA_TRACK_LANGUAGE, None),
                ("id", N_MEDIA_TRACK_ID, None),
                (
                    "inBandMetadataTrackDispatchType",
                    N_MEDIA_TEXT_TRACK_IN_BAND,
                    None,
                ),
                (
                    "mode",
                    N_MEDIA_TEXT_TRACK_MODE,
                    Some(N_MEDIA_TEXT_TRACK_MODE_SET),
                ),
                ("cues", N_MEDIA_TEXT_TRACK_CUES, None),
                ("activeCues", N_MEDIA_TEXT_TRACK_ACTIVE_CUES, None),
                (
                    "oncuechange",
                    N_MEDIA_TEXT_TRACK_ONCUECHANGE,
                    Some(N_MEDIA_TEXT_TRACK_ONCUECHANGE_SET),
                ),
            ],
            methods: &[
                Method {
                    name: "addCue",
                    id: N_MEDIA_TEXT_TRACK_ADD_CUE,
                    length: 1,
                },
                Method {
                    name: "removeCue",
                    id: N_MEDIA_TEXT_TRACK_REMOVE_CUE,
                    length: 1,
                },
            ],
            constants: &[],
        },
        MediaSpec {
            name: "TextTrackList",
            key: KEY_TEXT_TRACK_LIST,
            event_target: true,
            attrs: &[
                ("length", N_MEDIA_TRACK_LIST_LENGTH, None),
                (
                    "onchange",
                    N_MEDIA_TRACK_LIST_ONCHANGE,
                    Some(N_MEDIA_TRACK_LIST_ONCHANGE_SET),
                ),
                (
                    "onaddtrack",
                    N_MEDIA_TRACK_LIST_ONADDTRACK,
                    Some(N_MEDIA_TRACK_LIST_ONADDTRACK_SET),
                ),
                (
                    "onremovetrack",
                    N_MEDIA_TRACK_LIST_ONREMOVETRACK,
                    Some(N_MEDIA_TRACK_LIST_ONREMOVETRACK_SET),
                ),
            ],
            methods: &[Method {
                name: "getTrackById",
                id: N_MEDIA_TRACK_LIST_GET_BY_ID,
                length: 1,
            }],
            constants: &[],
        },
        MediaSpec {
            name: "TextTrackCueList",
            key: KEY_TEXT_TRACK_CUE_LIST,
            event_target: false,
            attrs: &[("length", N_MEDIA_CUE_LIST_LENGTH, None)],
            methods: &[Method {
                name: "getCueById",
                id: N_MEDIA_CUE_LIST_GET_BY_ID,
                length: 1,
            }],
            constants: &[],
        },
        MediaSpec {
            name: "TextTrackCue",
            key: KEY_TEXT_TRACK_CUE,
            event_target: true,
            attrs: &[
                ("track", N_MEDIA_CUE_TRACK, None),
                ("id", N_MEDIA_CUE_ID, Some(N_MEDIA_CUE_ID_SET)),
                ("startTime", N_MEDIA_CUE_START, Some(N_MEDIA_CUE_START_SET)),
                ("endTime", N_MEDIA_CUE_END, Some(N_MEDIA_CUE_END_SET)),
                (
                    "pauseOnExit",
                    N_MEDIA_CUE_PAUSE_ON_EXIT,
                    Some(N_MEDIA_CUE_PAUSE_ON_EXIT_SET),
                ),
                (
                    "onenter",
                    N_MEDIA_CUE_ONENTER,
                    Some(N_MEDIA_CUE_ONENTER_SET),
                ),
                ("onexit", N_MEDIA_CUE_ONEXIT, Some(N_MEDIA_CUE_ONEXIT_SET)),
            ],
            methods: &[],
            constants: &[],
        },
    ];
    let base_parent = event_target_proto;
    let mut cue_proto_saved: Option<Gc<'gc, JsCell>> = None;
    let mut cue_ctor_saved: Option<Gc<'gc, JsCell>> = None;
    for spec in &specs {
        let proto = ordinary(scope)?;
        set_proto(
            scope,
            proto,
            if spec.event_target {
                event_target_proto
            } else {
                object_proto
            },
        )?;
        for (name, getter, setter) in spec.attrs {
            if let Some(setter) = setter {
                def_dom_accessor(scope, proto, name, *getter, Some(*setter), function_proto)?;
            } else {
                def_dom_attribute(scope, proto, name, *getter, function_proto)?;
            }
        }
        if !spec.methods.is_empty() {
            install_enumerable(
                scope,
                proto,
                object_proto,
                string_proto,
                function_proto,
                spec.methods,
            )?;
        }
        def_brand(scope, proto, string_proto, spec.name)?;
        let parent = if spec.event_target {
            Some(event_target_ctor)
        } else {
            None
        };
        let ctor = def_interface(scope, spec.name, proto, function_proto, parent)?;
        if spec.name == "TextTrackCue" {
            cue_proto_saved = Some(proto);
            cue_ctor_saved = Some(ctor);
        }
        for (name, value) in spec.constants {
            let bits = crate::value::float_bits(*value);
            crate::native::def_num(scope, ctor, name, bits, false, true, false)?;
            crate::native::def_num(scope, proto, name, bits, false, true, false)?;
        }
        def_gc(scope, cache, spec.key, proto, false, false, false)?;
        def_gc(scope, global, spec.name, ctor, true, false, true)?;
    }
    let _ = base_parent;
    // VTTCue: constructible subclass of TextTrackCue (W3C `WebVTT` §6).
    let vtt_proto = ordinary(scope)?;
    if let (Some(cue_proto), Some(cue_ctor)) = (cue_proto_saved, cue_ctor_saved) {
        set_proto(scope, vtt_proto, cue_proto)?;
        for (key, getter, setter) in [
            ("region", N_MEDIA_VTT_REGION, Some(N_MEDIA_VTT_REGION_SET)),
            (
                "vertical",
                N_MEDIA_VTT_VERTICAL,
                Some(N_MEDIA_VTT_VERTICAL_SET),
            ),
            ("snapToLines", N_MEDIA_VTT_SNAP, Some(N_MEDIA_VTT_SNAP_SET)),
            ("line", N_MEDIA_VTT_LINE, Some(N_MEDIA_VTT_LINE_SET)),
            (
                "lineAlign",
                N_MEDIA_VTT_LINE_ALIGN,
                Some(N_MEDIA_VTT_LINE_ALIGN_SET),
            ),
            (
                "position",
                N_MEDIA_VTT_POSITION,
                Some(N_MEDIA_VTT_POSITION_SET),
            ),
            (
                "positionAlign",
                N_MEDIA_VTT_POSITION_ALIGN,
                Some(N_MEDIA_VTT_POSITION_ALIGN_SET),
            ),
            ("size", N_MEDIA_VTT_SIZE, Some(N_MEDIA_VTT_SIZE_SET)),
            ("align", N_MEDIA_VTT_ALIGN, Some(N_MEDIA_VTT_ALIGN_SET)),
            ("text", N_MEDIA_VTT_TEXT, Some(N_MEDIA_VTT_TEXT_SET)),
        ] {
            def_dom_accessor(scope, vtt_proto, key, getter, setter, function_proto)?;
        }
        install_enumerable(
            scope,
            vtt_proto,
            object_proto,
            string_proto,
            function_proto,
            &[Method {
                name: "getCueAsHTML",
                id: N_MEDIA_VTT_GET_CUE_HTML,
                length: 0,
            }],
        )?;
        def_brand(scope, vtt_proto, string_proto, "VTTCue")?;
        let vtt_ctor = def_constructible_interface(
            scope,
            "VTTCue",
            3,
            N_MEDIA_VTT_CUE_CTOR,
            vtt_proto,
            function_proto,
            Some(cue_ctor),
        )?;
        def_gc(scope, cache, KEY_VTT_CUE, vtt_proto, false, false, false)?;
        def_gc(scope, global, "VTTCue", vtt_ctor, true, false, true)?;
    }
    Ok(())
}

impl<'gc> Interp<'gc> {
    fn media_proto(&mut self, key: &str) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let proto = self.get_str(cache, key)?;
        proto
            .cell
            .ok_or_else(|| host("media prototype is not installed"))
    }

    fn media_alloc(
        &mut self,
        key: &str,
        brand: &str,
    ) -> Result<(Gc<'gc, JsCell>, Val<'gc>), Fail<'gc>> {
        let proto = self.media_proto(key)?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_MEDIA_OBJECT);
            cell.proto = token.field(proto);
            brand.clone_into(&mut cell.name);
            cell
        })?;
        Ok((cell, Val::from_cell(cell)))
    }

    fn media_check_any(
        &mut self,
        this: Val<'gc>,
        brands: &[&str],
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let name = self
            .scope
            .get(cell)
            .map_err(|_| host("GC failure"))?
            .name
            .clone();
        if !brands.contains(&name.as_str()) {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(cell)
    }

    fn media_hidden_get(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        key: &str,
        default: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &[brand])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(default)
        } else {
            Ok(value)
        }
    }

    fn media_hidden_set(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &[brand])?;
        self.def_val(cell, &PKey::Str(key.into()), value, true, false, true)?;
        Ok(Val::undef())
    }

    fn media_hidden_string(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        key: &str,
        default: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &[brand])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            self.new_string(default)
        } else {
            Ok(value)
        }
    }

    fn media_hidden_number(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        key: &str,
        default: f64,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &[brand])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::number(default))
        } else {
            Ok(Val::number(self.to_number(value)?))
        }
    }

    fn media_hidden_bool(
        &mut self,
        this: Val<'gc>,
        brand: &str,
        key: &str,
        default: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &[brand])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::bool(default))
        } else {
            Ok(Val::bool(self.to_boolean(value)?))
        }
    }

    fn media_handler_get(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let value = self.get_str(this, key)?;
        if !self.is_undefined(value) && self.is_callable(value)? {
            Ok(value)
        } else {
            Ok(Val::null())
        }
    }

    fn media_handler_set(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let stored = if self.is_callable(value)? {
            value
        } else {
            Val::null()
        };
        self.def_val(cell, &PKey::Str(key.into()), stored, true, false, true)?;
        Ok(Val::undef())
    }

    fn media_ranges_alloc(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, value) = self.media_alloc(KEY_TIME_RANGES, "TimeRanges")?;
        let ranges = self.new_array()?;
        self.def_val(
            cell,
            &PKey::Str("\0ranges".into()),
            ranges,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    fn time_ranges_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TimeRanges"])?;
        let _ = cell;
        let ranges = self.get_str(this, "\0ranges")?;
        let len = self.length_of(ranges)?;
        Ok(Val::number((len / 2.0).max(0.0).floor()))
    }

    fn time_ranges_bound(
        &mut self,
        this: Val<'gc>,
        index: Val<'gc>,
        start: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TimeRanges"])?;
        let _ = cell;
        let ranges = self.get_str(this, "\0ranges")?;
        let len = self.length_of(ranges)?;
        let count = (len / 2.0).max(0.0).floor();
        let idx = self.to_integer(index)?;
        if idx < 0.0 || idx >= count {
            return Err(self.dom_exception("IndexSizeError", "TimeRanges index is out of range"));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let slot = (idx as u32) * 2 + u32::from(!start);
        self.get_index(ranges, slot)
    }

    fn media_error_string(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["MediaError"])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::number(1.0))
        } else {
            Ok(Val::number(self.to_number(value)?))
        }
    }

    fn media_error_message(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["MediaError"])?;
        let value = self.get_str(this, "\0message")?;
        if self.is_undefined(value) {
            self.new_string("")
        } else {
            Ok(value)
        }
    }

    fn media_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) || !matches!(local.as_str(), "audio" | "video")
        {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn media_cache_slot(&mut self, handle: u64, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let cache = self.dom_cache_value()?;
        let key = format!("media.{name}.{handle}");
        let existing = self.get_str(cache, &key)?;
        if !self.is_undefined(existing) {
            return Ok(existing);
        }
        let value = match name {
            "buffered" | "played" | "seekable" => self.media_ranges_alloc()?,
            "audioTracks" => self.media_track_list_alloc(KEY_AUDIO_TRACK_LIST, "AudioTrackList")?,
            "videoTracks" => self.media_track_list_alloc(KEY_VIDEO_TRACK_LIST, "VideoTrackList")?,
            "textTracks" => self.media_track_list_alloc(KEY_TEXT_TRACK_LIST, "TextTrackList")?,
            _ => Val::null(),
        };
        self.set_str(cache, &key, value, true)?;
        Ok(value)
    }

    fn media_time_ranges_prop(
        &mut self,
        this: Val<'gc>,
        name: &str,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.media_element_handle(this)?;
        self.media_cache_slot(handle, name)
    }

    fn media_track_list_prop(&mut self, this: Val<'gc>, name: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.media_element_handle(this)?;
        self.media_cache_slot(handle, name)
    }

    fn media_element_load(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        self.set_str(this, "__aeMediaTime", Val::number(0.0), true)?;
        self.set_str(this, "__aeMediaPaused", Val::bool(true), true)?;
        self.set_str(this, "__aeMediaError", Val::null(), true)?;
        Ok(Val::undef())
    }

    fn media_element_can_play_type(
        &mut self,
        this: Val<'gc>,
        type_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        let _ = self.to_string(type_arg)?;
        // No audio/video backend is wired into this host, so the canPlayType
        // result is the empty string for every type.
        self.new_string("")
    }

    fn media_element_fast_seek(
        &mut self,
        this: Val<'gc>,
        time: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        let number = self.to_number(time)?;
        if !number.is_finite() {
            return Err(self.type_error("fastSeek time must be finite"));
        }
        let clamped = number.max(0.0);
        self.set_str(this, "__aeMediaTime", Val::number(clamped), true)?;
        Ok(Val::undef())
    }

    fn media_element_start_date(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        let date_ctor = self.get_str(Val::from_cell(self.global), "Date")?;
        self.construct(date_ctor, vec![Val::number(0.0)])
    }

    /// `HTMLMediaElement.prototype.play()`.
    ///
    /// Spec: WHATWG HTML §4.8.11.7 ("Playing the media resource") and
    /// §4.8.11.1 (`MediaError`). Because this host has no media decoder
    /// backend, no source is supported: `paused` stays `true`, `error` is set
    /// to a `MediaError` with `MEDIA_ERR_SRC_NOT_SUPPORTED`, and the returned
    /// promise rejects with a `NotSupportedError` `DOMException`.
    fn media_element_play(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        self.with_native_roots(|vm| {
            let this_root = vm.root_native(this);
            let this = this_root.get(vm);
            vm.set_str(this, "__aeMediaPaused", Val::bool(true), true)?;
            let existing = vm.get_str(this, "__aeMediaError")?;
            let already_unsupported = if vm.media_check_any(existing, &["MediaError"]).is_ok() {
                let code = vm.get_str(existing, "\0code")?;
                !vm.is_undefined(code)
                    && vm.to_number(code)?.to_bits() == MEDIA_ERR_SRC_NOT_SUPPORTED.to_bits()
            } else {
                false
            };
            if !already_unsupported {
                let (error_cell, error_val) = vm.media_alloc(KEY_MEDIA_ERROR, "MediaError")?;
                let error_cell_root = vm.root_cell(error_cell);
                let error_root = vm.root_native(error_val);
                let message = vm.new_string(NO_SUPPORTED_SOURCES)?;
                let error_cell = error_cell_root.get(vm);
                vm.def_val(
                    error_cell,
                    &PKey::Str("\0code".into()),
                    Val::number(MEDIA_ERR_SRC_NOT_SUPPORTED),
                    true,
                    false,
                    true,
                )?;
                vm.def_val(
                    error_cell,
                    &PKey::Str("\0message".into()),
                    message,
                    true,
                    false,
                    true,
                )?;
                let this = this_root.get(vm);
                vm.set_str(this, "__aeMediaError", error_root.get(vm), true)?;
            }
            let promise = vm.new_async_promise()?;
            let promise_root = vm.root_cell(promise);
            let reason = vm.dom_exception_value("NotSupportedError", NO_SUPPORTED_SOURCES)?;
            let promise = promise_root.get(vm);
            vm.async_reject_result(promise, reason)?;
            Ok(Val::from_cell(promise))
        })
    }

    fn media_element_pause(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_element_handle(this)?;
        self.set_str(this, "__aeMediaPaused", Val::bool(true), true)?;
        Ok(Val::undef())
    }

    fn media_track_list_alloc(&mut self, key: &str, brand: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let (cell, value) = self.media_alloc(key, brand)?;
        let tracks = self.new_array()?;
        self.def_val(
            cell,
            &PKey::Str("\0tracks".into()),
            tracks,
            true,
            false,
            true,
        )?;
        Ok(value)
    }

    fn track_list_push(&mut self, list: Val<'gc>, track: Val<'gc>) -> Result<(), Fail<'gc>> {
        let Some(list_cell) = list.cell else {
            return Err(host("track list is not an object"));
        };
        let tracks = self.get_str(list, "\0tracks")?;
        let len = self.length_of(tracks)?;
        let index = u32::try_from(len.max(0.0) as u64).unwrap_or(u32::MAX);
        self.create_data_index(tracks, index, track)?;
        self.set_length(tracks, f64::from(index.saturating_add(1)))?;
        self.def_val(list_cell, &PKey::Index(index), track, false, true, true)?;
        Ok(())
    }

    fn track_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["AudioTrackList", "VideoTrackList", "TextTrackList"])?;
        let tracks = self.get_str(this, "\0tracks")?;
        Ok(Val::number(self.length_of(tracks)?.max(0.0)))
    }

    fn track_list_get_by_id(
        &mut self,
        this: Val<'gc>,
        id: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["AudioTrackList", "VideoTrackList", "TextTrackList"])?;
        let target = self.to_string(id)?;
        let tracks = self.get_str(this, "\0tracks")?;
        let len = self.length_of(tracks)?;
        let len = u32::try_from(len.max(0.0) as u64).unwrap_or(0);
        for index in 0..len {
            let track = self.get_index(tracks, index)?;
            let track_id = self.get_str(track, "\0id")?;
            if !self.is_undefined(track_id) && self.to_string(track_id)? == target {
                return Ok(track);
            }
        }
        Ok(Val::null())
    }

    fn video_track_list_selected_index(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["VideoTrackList"])?;
        let tracks = self.get_str(this, "\0tracks")?;
        let len = self.length_of(tracks)?;
        let len = u32::try_from(len.max(0.0) as u64).unwrap_or(0);
        for index in 0..len {
            let track = self.get_index(tracks, index)?;
            let selected = self.get_str(track, "\0selected")?;
            if !self.is_undefined(selected) && self.to_boolean(selected)? {
                return Ok(Val::number(f64::from(index)));
            }
        }
        Ok(Val::number(-1.0))
    }

    fn media_element_add_text_track(
        &mut self,
        this: Val<'gc>,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.media_element_handle(this)?;
        if args.is_empty() {
            return Err(self.type_error("1 argument required, but only 0 present"));
        }
        let kind = self.to_string(args[0])?;
        if !matches!(
            kind.as_str(),
            "subtitles" | "captions" | "descriptions" | "chapters" | "metadata"
        ) {
            return Err(self.type_error(
                "kind must be subtitles, captions, descriptions, chapters, or metadata",
            ));
        }
        let label = match args.get(1).copied() {
            Some(v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => String::new(),
        };
        let language = match args.get(2).copied() {
            Some(v) if !self.is_undefined(v) => self.to_string(v)?,
            _ => String::new(),
        };
        let (_, track) = self.media_alloc(KEY_TEXT_TRACK, "TextTrack")?;
        let cell = track.cell.ok_or_else(|| host("TextTrack missing cell"))?;
        let kind_v = self.new_string(&kind)?;
        let label_v = self.new_string(&label)?;
        let lang_v = self.new_string(&language)?;
        let empty = self.new_string("")?;
        let mode = self.new_string("hidden")?;
        for (key, value) in [
            ("\0kind", kind_v),
            ("\0label", label_v),
            ("\0language", lang_v),
            ("\0id", empty),
            ("\0inBand", empty),
            ("\0mode", mode),
        ] {
            self.def_val(cell, &PKey::Str(key.into()), value, true, false, true)?;
        }
        let list = self.media_cache_slot(handle, "textTracks")?;
        self.track_list_push(list, track)?;
        Ok(track)
    }

    fn media_track_element_handle(&mut self, this: Val<'gc>) -> Result<u64, Fail<'gc>> {
        let handle = self.dom_element_handle(this)?;
        let ns = self.dom_host_call(|host| host.namespace_uri(handle))?;
        let local = self.dom_host_call(|host| host.local_name(handle))?;
        if ns.as_deref() != Some(HTML_NAMESPACE_URI) || local != "track" {
            return Err(self.type_error("Illegal invocation"));
        }
        Ok(handle)
    }

    fn media_track_element_ready_state(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_track_element_handle(this)?;
        Ok(Val::number(0.0))
    }

    fn media_track_element_track(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let handle = self.media_track_element_handle(this)?;
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        let existing = self.get_str(this, "\0track")?;
        if !self.is_undefined(existing) {
            return Ok(existing);
        }
        let attr = |vm: &mut Self, name: &str| -> Result<String, Fail<'gc>> {
            Ok(vm
                .dom_host_call(|host| host.get_attribute_ns(handle, None, name))?
                .unwrap_or_default())
        };
        let kind_attr = attr(self, "kind")?.to_ascii_lowercase();
        let kind = match kind_attr.as_str() {
            "captions" | "descriptions" | "chapters" | "metadata" | "subtitles" => kind_attr,
            _ => "subtitles".to_owned(),
        };
        let label = attr(self, "label")?;
        let language = attr(self, "srclang")?;
        let (track_cell, track) = self.media_alloc(KEY_TEXT_TRACK, "TextTrack")?;
        let kind_v = self.new_string(&kind)?;
        let label_v = self.new_string(&label)?;
        let lang_v = self.new_string(&language)?;
        let empty = self.new_string("")?;
        let mode = self.new_string("disabled")?;
        for (key, value) in [
            ("\0kind", kind_v),
            ("\0label", label_v),
            ("\0language", lang_v),
            ("\0id", empty),
            ("\0inBand", empty),
            ("\0mode", mode),
        ] {
            self.def_val(track_cell, &PKey::Str(key.into()), value, true, false, true)?;
        }
        self.def_val(cell, &PKey::Str("\0track".into()), track, true, false, true)?;
        Ok(track)
    }

    fn track_string_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            self.new_string("")
        } else {
            Ok(value)
        }
    }

    fn track_bool_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::bool(false))
        } else {
            Ok(Val::bool(self.to_boolean(value)?))
        }
    }

    fn track_set_bool_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("Illegal invocation"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("Illegal invocation"));
        }
        let flag = self.to_boolean(value)?;
        self.def_val(
            cell,
            &PKey::Str(key.into()),
            Val::bool(flag),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn text_track_set_mode(
        &mut self,
        this: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TextTrack"])?;
        let mode = self.to_string(value)?;
        if !matches!(mode.as_str(), "disabled" | "hidden" | "showing") {
            return Err(self.type_error("mode must be disabled, hidden, or showing"));
        }
        let mode_v = self.new_string(&mode)?;
        self.def_val(cell, &PKey::Str("\0mode".into()), mode_v, true, false, true)?;
        Ok(Val::undef())
    }

    fn text_track_cue_list(
        &mut self,
        track: Val<'gc>,
        active: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let key = if active { "\0activeCues" } else { "\0cues" };
        let existing = self.get_str(track, key)?;
        if !self.is_undefined(existing) {
            return Ok(existing);
        }
        let (cell, list) = self.media_alloc(KEY_TEXT_TRACK_CUE_LIST, "TextTrackCueList")?;
        let cues = self.new_array()?;
        self.def_val(cell, &PKey::Str("\0cues".into()), cues, true, false, true)?;
        let Some(track_cell) = track.cell else {
            return Err(host("TextTrack is not an object"));
        };
        self.def_val(track_cell, &PKey::Str(key.into()), list, true, false, true)?;
        Ok(list)
    }

    fn text_track_cues(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrack"])?;
        self.text_track_cue_list(this, false)
    }

    fn text_track_active_cues(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrack"])?;
        self.text_track_cue_list(this, true)
    }

    fn cue_brand(&mut self, value: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("parameter 1 is not of type 'TextTrackCue'"));
        };
        if self.kind(cell)? != KIND_MEDIA_OBJECT {
            return Err(self.type_error("parameter 1 is not of type 'TextTrackCue'"));
        }
        let name = self
            .scope
            .get(cell)
            .map_err(|_| host("GC failure"))?
            .name
            .clone();
        if !matches!(name.as_str(), "TextTrackCue" | "VTTCue") {
            return Err(self.type_error("parameter 1 is not of type 'TextTrackCue'"));
        }
        Ok(cell)
    }

    fn text_track_add_cue(&mut self, this: Val<'gc>, cue: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrack"])?;
        let cue_cell = self.cue_brand(cue)?;
        let existing_track = self.get_str(cue, "\0track")?;
        if !self.is_undefined(existing_track) && !self.is_null(existing_track) {
            return Err(self.dom_exception(
                "InvalidStateError",
                "the cue already belongs to a text track",
            ));
        }
        let list = self.text_track_cue_list(this, false)?;
        let cues = self.get_str(list, "\0cues")?;
        let len = self.length_of(cues)?;
        let idx = u32::try_from(len.max(0.0) as u64).unwrap_or(u32::MAX);
        self.create_data_index(cues, idx, cue)?;
        self.set_length(cues, f64::from(idx.saturating_add(1)))?;
        if let Some(list_cell) = list.cell {
            self.def_val(list_cell, &PKey::Index(idx), cue, false, true, true)?;
        }
        self.def_val(
            cue_cell,
            &PKey::Str("\0track".into()),
            this,
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn text_track_remove_cue(
        &mut self,
        this: Val<'gc>,
        cue: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrack"])?;
        let cue_cell = self.cue_brand(cue)?;
        let list = self.text_track_cue_list(this, false)?;
        let cues = self.get_str(list, "\0cues")?;
        let len = self.length_of(cues)?;
        let len_u32 = u32::try_from(len.max(0.0) as u64).unwrap_or(0);
        let mut found = None;
        for index in 0..len_u32 {
            let entry = self.get_index(cues, index)?;
            if self.same_value(entry, cue)? {
                found = Some(index);
                break;
            }
        }
        let Some(index) = found else {
            return Err(
                self.dom_exception("NotFoundError", "the cue is not in this track's cue list")
            );
        };
        let new_cues = self.new_array()?;
        let mut out_index = 0u32;
        for old_index in 0..len_u32 {
            if old_index == index {
                continue;
            }
            let entry = self.get_index(cues, old_index)?;
            self.create_data_index(new_cues, out_index, entry)?;
            out_index += 1;
        }
        self.set_length(new_cues, f64::from(out_index))?;
        let Some(list_cell) = list.cell else {
            return Err(host("TextTrackCueList is not an object"));
        };
        self.scope
            .mutate_cell(list_cell, |cell, _| {
                cell.props.retain(|prop| {
                    !matches!(&prop.key, crate::cell::Key::Str(name) if name.parse::<u32>().is_ok())
                });
            })
            .map_err(|_| host("GC failure"))?;
        for new_index in 0..out_index {
            let entry = self.get_index(new_cues, new_index)?;
            self.def_val(list_cell, &PKey::Index(new_index), entry, false, true, true)?;
        }
        self.def_val(
            list_cell,
            &PKey::Str("\0cues".into()),
            new_cues,
            true,
            false,
            true,
        )?;
        self.def_val(
            cue_cell,
            &PKey::Str("\0track".into()),
            Val::null(),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn cue_list_length(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrackCueList"])?;
        let cues = self.get_str(this, "\0cues")?;
        Ok(Val::number(self.length_of(cues)?.max(0.0)))
    }

    fn cue_list_get_by_id(&mut self, this: Val<'gc>, id: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        self.media_check_any(this, &["TextTrackCueList"])?;
        let target = self.to_string(id)?;
        let cues = self.get_str(this, "\0cues")?;
        let len = self.length_of(cues)?;
        let len = u32::try_from(len.max(0.0) as u64).unwrap_or(0);
        for index in 0..len {
            let cue = self.get_index(cues, index)?;
            let cue_id = self.get_str(cue, "\0id")?;
            if !self.is_undefined(cue_id) && self.to_string(cue_id)? == target {
                return Ok(cue);
            }
        }
        Ok(Val::null())
    }

    fn cue_track(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let value = self.get_str(this, "\0track")?;
        if self.is_undefined(value) {
            Ok(Val::null())
        } else {
            Ok(value)
        }
    }

    fn cue_string_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            self.new_string("")
        } else {
            Ok(value)
        }
    }

    fn cue_set_string_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let text = self.to_string(value)?;
        let text_v = self.new_string(&text)?;
        self.def_val(cell, &PKey::Str(key.into()), text_v, true, false, true)?;
        Ok(Val::undef())
    }

    fn cue_number_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::number(0.0))
        } else {
            Ok(Val::number(self.to_number(value)?))
        }
    }

    fn cue_set_number_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
        unrestricted: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let number = self.to_number(value)?;
        if !unrestricted && !number.is_finite() {
            return Err(self.type_error("startTime must be finite"));
        }
        self.def_val(
            cell,
            &PKey::Str(key.into()),
            Val::number(number),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn cue_bool_prop(&mut self, this: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let value = self.get_str(this, key)?;
        if self.is_undefined(value) {
            Ok(Val::bool(false))
        } else {
            Ok(Val::bool(self.to_boolean(value)?))
        }
    }

    fn cue_set_bool_prop(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["TextTrackCue", "VTTCue"])?;
        let flag = self.to_boolean(value)?;
        self.def_val(
            cell,
            &PKey::Str(key.into()),
            Val::bool(flag),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn vtt_cue_constructor(
        &mut self,
        args: &[Val<'gc>],
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor VTTCue requires 'new'"));
        }
        if args.len() < 3 {
            return Err(self.type_error("3 arguments required, but only 2 present"));
        }
        let start = self.to_number(args[0])?;
        if !start.is_finite() {
            return Err(self.type_error("startTime must be finite"));
        }
        let end = self.to_number(args[1])?;
        let text = self.to_string(args[2])?;
        let (cell, cue) = self.media_alloc(KEY_VTT_CUE, "VTTCue")?;
        let text_v = self.new_string(&text)?;
        for (key, value) in [
            ("\0track", Val::null()),
            ("\0id", self.new_string("")?),
            ("\0startTime", Val::number(start)),
            ("\0endTime", Val::number(end)),
            ("\0pauseOnExit", Val::bool(false)),
            ("\0region", Val::null()),
            ("\0vertical", self.new_string("")?),
            ("\0snapToLines", Val::bool(true)),
            ("\0line", self.new_string("auto")?),
            ("\0lineAlign", self.new_string("start")?),
            ("\0position", self.new_string("auto")?),
            ("\0positionAlign", self.new_string("center")?),
            ("\0size", Val::number(100.0)),
            ("\0align", self.new_string("center")?),
            ("\0text", text_v),
        ] {
            self.def_val(cell, &PKey::Str(key.into()), value, true, false, true)?;
        }
        apply_new_target(self, cue, new_target)
    }

    fn vtt_set_enum(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
        allowed: &[&str],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["VTTCue"])?;
        let text = self.to_string(value)?;
        if !allowed.contains(&text.as_str()) {
            return Err(self.type_error("invalid enumeration value"));
        }
        let v = self.new_string(&text)?;
        self.def_val(cell, &PKey::Str(key.into()), v, true, false, true)?;
        Ok(Val::undef())
    }

    fn vtt_set_bool(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["VTTCue"])?;
        let flag = self.to_boolean(value)?;
        self.def_val(
            cell,
            &PKey::Str(key.into()),
            Val::bool(flag),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn vtt_set_line_position(
        &mut self,
        this: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["VTTCue"])?;
        let stored = if self.is_string(value)? {
            let text = self.to_string(value)?;
            if !text.eq_ignore_ascii_case("auto") {
                return Err(self.type_error("line/position must be a number or 'auto'"));
            }
            self.new_string("auto")?
        } else {
            let number = self.to_number(value)?;
            if !number.is_finite() {
                return Err(self.type_error("line/position must be finite"));
            }
            Val::number(number)
        };
        self.def_val(cell, &PKey::Str(key.into()), stored, true, false, true)?;
        Ok(Val::undef())
    }

    fn vtt_set_size(&mut self, value: Val<'gc>, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let cell = self.media_check_any(this, &["VTTCue"])?;
        let number = self.to_number(value)?;
        if !number.is_finite() || !(0.0..=100.0).contains(&number) {
            return Err(self.type_error("size must be between 0 and 100"));
        }
        self.def_val(
            cell,
            &PKey::Str("\0size".into()),
            Val::number(number),
            true,
            false,
            true,
        )?;
        Ok(Val::undef())
    }

    fn vtt_get_cue_as_html(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let _ = self.media_check_any(this, &["VTTCue"])?;
        let text = self.media_hidden_string(this, "VTTCue", "\0text", "")?;
        let text = self.to_string(text)?;
        let document = self.dom_host_call(|host| Ok(host.handle_of_document()))?;
        let fragment = self.dom_host_call(|host| host.create_document_fragment_in(document))?;
        let text_handle = self.dom_host_call(|host| host.create_text_in(document, &text))?;
        self.dom_host_call(|host| host.append_child(fragment, text_handle))?;
        self.dom_wrap(fragment)
    }
}

#[cfg(test)]
#[path = "media_extra_tests.rs"]
mod tests;
