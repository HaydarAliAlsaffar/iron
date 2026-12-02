use std::{env::current_dir, ptr::null_mut};

use objc2::{DeclaredClass, Message, rc::Retained, runtime::ProtocolObject};
use objc2_foundation::{NSData, NSError, NSString, NSURL, NSURLResponse};
use objc2_web_kit::{WKDownload, WKNavigationAction, WKNavigationResponse};

#[cfg(target_os = "ios")]
use crate::wkwebview::ios::WKWebView::WKWebView;
#[cfg(target_os = "macos")]
use objc2_web_kit::WKWebView;

use super::class::{
  wry_download_delegate::WryDownloadDelegate, wry_navigation_delegate::WryNavigationDelegate,
};

// Iron patch: the download whose callback is running (main thread), or None.
thread_local! {
  static CURRENT: std::cell::RefCell<Option<Retained<WKDownload>>> = const { std::cell::RefCell::new(None) };
}

/// Iron patch: inside the download started or completed handler (macOS, main thread), the WKDownload
/// it is about. None anywhere else.
pub fn current_download() -> Option<Retained<WKDownload>> {
  CURRENT.with(|c| c.borrow().clone())
}

fn with_current<T>(download: &WKDownload, f: impl FnOnce() -> T) -> T {
  CURRENT.with(|c| *c.borrow_mut() = Some(download.retain()));
  let out = f();
  CURRENT.with(|c| *c.borrow_mut() = None);
  out
}

/// Iron patch: hand a download started with `startDownloadUsingRequest:` to `webview`'s own download
/// delegate, so it reaches the same started and completed handlers as a download from a page. False
/// when the view's navigation delegate is not wry's or has no download handler. Main thread.
pub fn adopt_download(webview: &WKWebView, download: &WKDownload) -> bool {
  unsafe {
    let Some(nav) = webview.navigationDelegate() else { return false };
    let any: &objc2::runtime::AnyObject = (*nav).as_ref();
    let Some(nav) = any.downcast_ref::<WryNavigationDelegate>() else { return false };
    match &nav.ivars().download_delegate {
      Some(delegate) => {
        download.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
        keep(download, delegate);
        true
      }
      None => false,
    }
  }
}

// Iron patch: WebKit holds a download's delegate weakly, and the delegate belongs to the tab. Each
// download keeps its delegate here (strong) from the moment it is set until the download ends, so
// its redirect check still runs after the tab closes. Main thread.
thread_local! {
  static LIVE: std::cell::RefCell<Vec<(Retained<WKDownload>, Retained<WryDownloadDelegate>)>> =
    const { std::cell::RefCell::new(Vec::new()) };
}

fn keep(download: &WKDownload, delegate: &Retained<WryDownloadDelegate>) {
  LIVE.with(|l| {
    let mut l = l.borrow_mut();
    if !l.iter().any(|(d, _)| &**d == download) {
      l.push((download.retain(), delegate.clone()));
    }
  });
}

/// Iron patch: let go of a download's delegate. wry does it when WebKit reports the end; the app
/// calls it after its own `cancel:` (WebKit reports nothing then). Main thread.
pub fn release_download(download: &WKDownload) {
  LIVE.with(|l| l.borrow_mut().retain(|(d, _)| &**d != download));
}

/// Iron patch: every download that has a wry delegate and has not ended. Main thread.
pub fn live_downloads() -> Vec<Retained<WKDownload>> {
  LIVE.with(|l| l.borrow().iter().map(|(d, _)| d.clone()).collect())
}

// Iron patch: the app's check for every download redirect (true = follow it). Set once at start.
static REDIRECT_CHECK: std::sync::OnceLock<Box<dyn Fn(&str) -> bool + Send + Sync>> =
  std::sync::OnceLock::new();

/// Iron patch: set the check a download redirect target must pass. Without it every redirect of a
/// download is cancelled (fail closed). Only the first call counts.
pub fn set_download_redirect_check(check: Box<dyn Fn(&str) -> bool + Send + Sync>) {
  let _ = REDIRECT_CHECK.set(check);
}

pub(crate) fn download_redirect_allowed(url: Option<Retained<NSURL>>) -> bool {
  let Some(url) = url.and_then(|u| u.absoluteString()) else { return false };
  REDIRECT_CHECK.get().is_some_and(|check| check(&url.to_string()))
}

// Download action handler
pub(crate) fn navigation_download_action(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
  _action: &WKNavigationAction,
  download: &WKDownload,
) {
  unsafe {
    if let Some(delegate) = &this.ivars().download_delegate {
      let proto_delegate = ProtocolObject::from_ref(&**delegate);
      download.setDelegate(Some(proto_delegate));
      keep(download, delegate);
    }
  }
}

// Download response handler
pub(crate) fn navigation_download_response(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
  _response: &WKNavigationResponse,
  download: &WKDownload,
) {
  unsafe {
    if let Some(delegate) = &this.ivars().download_delegate {
      let proto_delegate = ProtocolObject::from_ref(&**delegate);
      download.setDelegate(Some(proto_delegate));
      keep(download, delegate);
    }
  }
}

pub(crate) fn download_policy(
  this: &WryDownloadDelegate,
  download: &WKDownload,
  _response: &NSURLResponse,
  suggested_filename: &NSString,
  completion_handler: &block2::Block<dyn Fn(*const NSURL)>,
) {
  unsafe {
    let request = download.originalRequest().unwrap();
    let url = request.URL().unwrap().absoluteString().unwrap();
    let suggested_filename = suggested_filename.to_string();
    let mut download_destination =
      dirs::download_dir().unwrap_or_else(|| current_dir().unwrap_or_default());

    download_destination.push(&suggested_filename);

    let (suggested_filename, ext) = suggested_filename
      .split_once('.')
      .map(|(base, ext)| (base, format!(".{ext}")))
      .unwrap_or((&suggested_filename, "".to_string()));

    // WebView2 does not overwrite files but appends numbers
    let mut counter = 1;
    while download_destination.exists() {
      download_destination.set_file_name(format!("{suggested_filename} ({counter}){ext}"));
      counter += 1;
    }

    let started_fn = &this.ivars().started;
    if let Some(started_fn) = started_fn {
      let mut started_fn = started_fn.borrow_mut();
      match with_current(download, || started_fn(url.to_string(), &mut download_destination)) {
        true => {
          let path = NSString::from_str(&download_destination.display().to_string());
          let ns_url = NSURL::fileURLWithPath_isDirectory(&path, false);
          (*completion_handler).call((Retained::as_ptr(&ns_url),))
        }
        false => {
          (*completion_handler).call((null_mut(),));
          // Iron patch: refused, so it ends here (no redirect can follow a destination answer).
          release_download(download);
        }
      };
    } else {
      #[cfg(feature = "tracing")]
      tracing::warn!("WebView instance is dropped! This navigation handler shouldn't be called.");
      (*completion_handler).call((null_mut(),));
    }
  }
}

pub(crate) fn download_did_finish(this: &WryDownloadDelegate, download: &WKDownload) {
  unsafe {
    let original_request = download.originalRequest().unwrap();
    let url = original_request.URL().unwrap().absoluteString().unwrap();
    if let Some(completed_fn) = this.ivars().completed.clone() {
      with_current(download, || completed_fn(url.to_string(), None, true));
    }
    release_download(download);
  }
}

pub(crate) fn download_did_fail(
  this: &WryDownloadDelegate,
  download: &WKDownload,
  error: &NSError,
  _resume_data: &NSData,
) {
  unsafe {
    #[cfg(debug_assertions)]
    {
      let description = error.localizedDescription().to_string();
      eprintln!("Download failed with error: {description}");
    }

    let original_request = download.originalRequest().unwrap();
    let url = original_request.URL().unwrap().absoluteString().unwrap();
    if let Some(completed_fn) = this.ivars().completed.clone() {
      with_current(download, || completed_fn(url.to_string(), None, false));
    }
    release_download(download);
  }
}
