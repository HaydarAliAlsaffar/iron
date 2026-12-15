// Iron's own YouTube ad fallback (cosmetics.rs adds it to YouTube frames on Full sites, Mac and
// Windows). uBO's rules remove the ad payload before the player sees it. When YouTube gets an ad
// past them anyway (a new delivery path, or an ad stitched into the video stream), the player
// marks itself with the class "ad-showing". While that class is on, this script mutes the video,
// plays it at 16x and presses Skip. When the class goes, it puts the user's volume and speed back.
// It does not seek: a stitched ad shares the video's timeline, so a seek would skip the video too.
// Cost: one class observer on the player, and a 1 s look for the player (30 s at most per page).
(function () {
  'use strict';
  if (window.__ironYtAds) return;
  window.__ironYtAds = true;
  var SKIP = '.ytp-skip-ad-button, .ytp-ad-skip-button, .ytp-ad-skip-button-modern, .ytp-ad-skip-button-slot button';
  var FAST = 16;
  var player = null;
  var saved = null; // { video, muted, rate } while an ad plays

  function video() {
    return player && (player.querySelector('video.html5-main-video') || player.querySelector('video'));
  }
  function inAd() {
    return !!player && player.classList.contains('ad-showing');
  }
  function speedUp() {
    var v = video();
    if (!v) return;
    if (!saved || saved.video !== v) {
      saved = { video: v, muted: v.muted, rate: v.playbackRate === FAST ? 1 : v.playbackRate };
    }
    try { if (!v.muted) v.muted = true; } catch (e) {}
    try { if (v.playbackRate !== FAST) v.playbackRate = FAST; } catch (e) {}
    var b = player.querySelector(SKIP);
    if (b) { try { b.click(); } catch (e) {} }
  }
  function restore() {
    if (!saved) return;
    var s = saved;
    saved = null;
    try { if (s.video.playbackRate === FAST) s.video.playbackRate = s.rate; } catch (e) {}
    try { if (s.video.muted && !s.muted) s.video.muted = false; } catch (e) {}
  }
  function check() {
    if (inAd()) speedUp(); else restore();
  }
  // YouTube resets the speed when the next ad in a pod starts: catch it in the video's own event.
  function onRate(e) {
    if (inAd() && e.target && e.target.playbackRate !== FAST) speedUp();
  }
  var observer = new MutationObserver(check);
  function attach(p) {
    if (p === player) return;
    observer.disconnect();
    player = p;
    observer.observe(p, { attributes: true, attributeFilter: ['class'] });
    p.addEventListener('ratechange', onRate, true);
    p.addEventListener('playing', check, true);
    check();
  }
  var timer = 0, tries = 0;
  function stop() {
    if (timer) { clearInterval(timer); timer = 0; }
  }
  function find() {
    var p = document.getElementById('movie_player') || document.querySelector('.html5-video-player');
    if (p && p.isConnected) {
      attach(p);
      stop();
      return true;
    }
    // Pages with no player (the home feed) stop looking after 30 s, until the next navigation.
    if (++tries >= 30) stop();
    return false;
  }
  function look() {
    tries = 0;
    if (!find() && !timer) timer = setInterval(find, 1000);
  }
  // YouTube is a one-page app: the player can be replaced after an in-page navigation.
  document.addEventListener('yt-navigate-finish', look, true);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', look, { once: true });
  else look();
})();
