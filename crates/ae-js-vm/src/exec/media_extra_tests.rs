//! Regression tests for `HTMLMediaElement.prototype.play()` on unsupported sources.
//!
//! Spec: WHATWG HTML §4.8.11.7 ("Playing the media resource") and §4.8.11.1 (`MediaError`).

use crate::{Realm, VmError};

fn media_realm() -> Result<Realm, VmError> {
    let mut realm = Realm::new()?;
    let mut dom = crate::dom_tests::TestDom::new();
    dom.add_skeleton();
    realm.install_dom(Box::new(dom))?;
    Ok(realm)
}

#[test]
fn play_on_unsupported_source_rejects_keeps_paused_and_sets_error() -> Result<(), VmError> {
    let mut realm = media_realm()?;
    realm.eval(
        "var video = document.createElement('video');
         video.src = 'clip.mp4';
         var settled = 'pending';
         var rejectedName = '';
         var isDomException = false;
         var errMsg = '';
         var promise = video.play();
         promise.then(
           function () { settled = 'fulfilled'; },
           function (err) {
             settled = 'rejected';
             isDomException = err instanceof DOMException;
             rejectedName = err && err.name;
             errMsg = err && err.message;
           }
         );",
    )?;
    let result = realm.eval(
        "settled
         + '|' + isDomException
         + '|' + rejectedName
         + '|' + (errMsg.length > 0)
         + '|' + video.paused
         + '|' + (video.error instanceof MediaError)
         + '|' + (video.error && video.error.code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED)
         + '|' + (video.error && video.error.message.length > 0)",
    )?;
    assert_eq!(
        result.value,
        "rejected|true|NotSupportedError|true|true|true|true|true"
    );
    Ok(())
}

#[test]
fn play_without_source_on_audio_rejects_and_repeated_play_preserves_error() -> Result<(), VmError> {
    let mut realm = media_realm()?;
    realm.eval(
        "var audio = document.createElement('audio');
         var first = '';
         var second = '';
         var afterLoad = '';
         var p1 = audio.play();
         var err1 = audio.error;
         p1.catch(function (e) { first = e.name; });
         var p2 = audio.play();
         var err2 = audio.error;
         p2.catch(function (e) { second = e.name; });
         var samePromise = p1 === p2;
         var sameError = err1 !== null && err1 === err2;
         audio.load();
         var cleared = audio.error === null && audio.paused === true;
         var p3 = audio.play();
         p3.catch(function (e) { afterLoad = e.name; });
         var resetError = audio.error !== null && audio.error.code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED;",
    )?;
    let result = realm.eval(
        "first + '|' + second + '|' + afterLoad + '|' + samePromise + '|' + sameError + '|' + cleared + '|' + resetError + '|' + audio.paused",
    )?;
    assert_eq!(
        result.value,
        "NotSupportedError|NotSupportedError|NotSupportedError|false|true|true|true|true"
    );
    Ok(())
}
