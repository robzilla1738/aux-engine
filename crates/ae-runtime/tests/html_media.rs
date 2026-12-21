//! HTML media interfaces, tracks, cues, and `TimeRanges` regression tests.
//!
//! Spec: WHATWG HTML §4.8.8 (`HTMLMediaElement`), §4.8.9 (`MediaError`),
//! §4.8.10 (`AudioTrack`, `AudioTrackList`), §4.8.11 (`VideoTrack`,
//! `VideoTrackList`), §4.8.12 (`TextTrack`, `TextTrackList`,
//! `TextTrackCue`, `TextTrackCueList`), §4.8.14 (`HTMLTrackElement`), and
//! §4.8.10.1 (`TimeRanges`), plus W3C `WebVTT` §6 (`VTTCue`).

use ae_runtime::WindowProxy;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn window() -> TestResult<WindowProxy> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    Ok(window)
}

fn assert_eval(window: &mut WindowProxy, source: &str, expected: &str) -> TestResult {
    let actual = window.eval(source)?.value;
    assert_eq!(actual, expected, "{source}");
    Ok(())
}

#[test]
fn media_idl_surfaces_and_prototype_chain() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var interfaces = [ \
           [TimeRanges, ['length','start','end'], null], \
           [MediaError, ['code','message'], null], \
           [AudioTrack, ['id','kind','label','language','enabled'], null], \
           [AudioTrackList, ['length','getTrackById','onchange','onaddtrack','onremovetrack'], EventTarget], \
           [VideoTrack, ['id','kind','label','language','selected'], null], \
           [VideoTrackList, ['length','selectedIndex','getTrackById','onchange','onaddtrack','onremovetrack'], EventTarget], \
           [TextTrack, ['kind','label','language','id','inBandMetadataTrackDispatchType','mode','cues','activeCues','addCue','removeCue','oncuechange'], EventTarget], \
           [TextTrackList, ['length','getTrackById','onchange','onaddtrack','onremovetrack'], EventTarget], \
           [TextTrackCueList, ['length','getCueById'], null], \
           [TextTrackCue, ['track','id','startTime','endTime','pauseOnExit','onenter','onexit'], EventTarget], \
           [VTTCue, ['region','vertical','snapToLines','line','lineAlign','position','positionAlign','size','align','text','getCueAsHTML'], TextTrackCue] ]; \
         var ok = interfaces.every(function (row) { \
           var ctor = row[0]; \
           var proto = ctor.prototype; \
           var parent = row[2]; \
           var parentOk = parent === null \
             ? Object.getPrototypeOf(proto) === Object.prototype \
             : Object.getPrototypeOf(proto) === parent.prototype \
               && Object.getPrototypeOf(ctor) === parent; \
           return typeof ctor === 'function' && ctor.length === (ctor === VTTCue ? 3 : 0) \
             && proto.constructor === ctor && parentOk \
             && row[1].every(function (name) { \
               var d = Object.getOwnPropertyDescriptor(proto, name); \
               return !!d && d.enumerable === true; \
             }); \
         }); \
         var constants = MediaError.MEDIA_ERR_ABORTED === 1 \
           && MediaError.MEDIA_ERR_NETWORK === 2 && MediaError.MEDIA_ERR_DECODE === 3 \
           && MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED === 4 \
           && MediaError.prototype.MEDIA_ERR_DECODE === 3 \
           && HTMLMediaElement.NETWORK_EMPTY === 0 \
           && HTMLMediaElement.HAVE_ENOUGH_DATA === 4 \
           && HTMLTrackElement.NONE === 0 && HTMLTrackElement.ERROR === 3; \
         ok && constants && VTTCue.length === 3 \
           && Object.getPrototypeOf(VTTCue) === TextTrackCue",
        "true",
    )?;
    Ok(())
}

#[test]
fn media_element_timeranges_and_playback_state() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var video = document.createElement('video'); \
         document.body.appendChild(video); \
         var ranges = video.buffered; \
         var rangesOk = ranges instanceof TimeRanges && ranges.length === 0; \
         var startError = 0, endError = 0; \
         try { ranges.start(0); } catch (e) { if (e.name === 'IndexSizeError') startError++; } \
         try { ranges.end(0); } catch (e) { if (e.name === 'IndexSizeError') endError++; } \
         var same = video.buffered === ranges && video.played.length === 0 \
           && video.seekable.length === 0; \
         var type = video.canPlayType('video/mp4'); \
         var src = video.src = 'clip.mp4'; \
         video.fastSeek(2.5); \
         var timeOk = video.currentTime === 2.5; \
         var pausedOk = video.paused === true; \
         video.pause(); \
         var promise = video.play(); \
         var promiseOk = promise instanceof Promise; \
         var track = video.addTextTrack('captions', 'English', 'en'); \
         var tracksOk = video.textTracks instanceof TextTrackList \
           && video.textTracks.length === 1 && video.textTracks[0] === track \
           && video.textTracks.getTrackById('') === track; \
         var dates = video.getStartDate() instanceof Date; \
         rangesOk && startError === 1 && endError === 1 && same \
           && type === '' && src.indexOf('clip.mp4') !== -1 && timeOk && pausedOk \
           && promiseOk && tracksOk && dates",
        "true",
    )?;
    Ok(())
}

#[test]
fn text_track_cues_vtt_cue_and_track_element_work() -> TestResult {
    let mut window = window()?;
    assert_eval(
        &mut window,
        "var video = document.createElement('video'); \
         var track = video.addTextTrack('subtitles', 'Subs', 'fr'); \
         var fields = track.kind === 'subtitles' && track.label === 'Subs' \
           && track.language === 'fr' && track.id === '' \
           && track.mode === 'hidden' && track.inBandMetadataTrackDispatchType === ''; \
         track.mode = 'showing'; \
         var list = track.cues; \
         var listOk = list instanceof TextTrackCueList && list.length === 0 \
           && track.activeCues instanceof TextTrackCueList; \
         var cue = new VTTCue(1, 4, 'Hello <b>world</b>'); \
         var cueOk = cue instanceof VTTCue && cue instanceof TextTrackCue \
           && cue instanceof EventTarget && Object.getPrototypeOf(cue) === VTTCue.prototype \
           && cue.startTime === 1 && cue.endTime === 4 && cue.text === 'Hello <b>world</b>' \
           && cue.snapToLines === true && cue.line === 'auto' && cue.position === 'auto' \
           && cue.size === 100 && cue.vertical === '' && cue.align === 'center' \
           && cue.lineAlign === 'start' && cue.positionAlign === 'center' \
           && cue.pauseOnExit === false && cue.track === null; \
         cue.id = 'c1'; cue.pauseOnExit = true; cue.startTime = 1.5; \
         cue.endTime = Infinity; cue.line = 3; cue.position = 20; cue.size = 50; \
         cue.vertical = 'rl'; cue.align = 'left'; cue.lineAlign = 'end'; cue.positionAlign = 'line-left'; \
         var setters = cue.id === 'c1' && cue.pauseOnExit === true \
           && cue.startTime === 1.5 && cue.endTime === Infinity \
           && cue.line === 3 && cue.position === 20 && cue.size === 50 \
           && cue.vertical === 'rl' && cue.align === 'left' \
           && cue.lineAlign === 'end' && cue.positionAlign === 'line-left'; \
         var invalid = 0; \
         try { cue.size = 101; } catch (e) { if (e instanceof TypeError) invalid++; } \
         try { cue.vertical = 'up'; } catch (e) { if (e instanceof TypeError) invalid++; } \
         try { cue.startTime = NaN; } catch (e) { if (e instanceof TypeError) invalid++; } \
         var added = track.addCue(cue); \
         var cueList = track.cues; \
         var addedOk = added === undefined && list === cueList \
           && cueList.length === 1 && cueList[0] === cue \
           && cueList.getCueById('c1') === cue && cueList.getCueById('nope') === null \
           && cue.track === track; \
         var dup = 0, missing = 0; \
         try { track.addCue(cue); } catch (e) { if (e.name === 'InvalidStateError') dup++; } \
         var other = new VTTCue(0, 1, 'Other'); \
         try { track.removeCue(other); } catch (e) { if (e.name === 'NotFoundError') missing++; } \
         var removed = track.removeCue(cue); \
         var removedOk = removed === undefined && track.cues.length === 0 \
           && track.cues[0] === undefined && cue.track === null; \
         track.addCue(other); \
         var fragment = other.getCueAsHTML(); \
         var fragmentOk = fragment instanceof DocumentFragment \
           && fragment.textContent === 'Other'; \
         var el = document.createElement('track'); \
         el.setAttribute('kind', 'captions'); el.setAttribute('label', 'L'); \
         el.setAttribute('srclang', 'de'); \
         var trackEl = el.track; \
         var trackElOk = el.readyState === 0 && trackEl instanceof TextTrack \
           && el.track === trackEl && trackEl.kind === 'captions' \
           && trackEl.label === 'L' && trackEl.language === 'de'; \
         fields && listOk && cueOk && setters && invalid === 3 && addedOk \
           && dup === 1 && missing === 1 && removedOk && fragmentOk && trackElOk",
        "true",
    )?;
    Ok(())
}
