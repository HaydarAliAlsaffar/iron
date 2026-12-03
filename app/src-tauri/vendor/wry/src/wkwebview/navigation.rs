use objc2::DeclaredClass;
use objc2_foundation::{NSHTTPURLResponse, NSObjectProtocol, NSString, NSURLResponse, ns_string};
use objc2_web_kit::{
  WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationResponse,
  WKNavigationResponsePolicy, WKNavigationType,
};

#[cfg(target_os = "ios")]
use crate::wkwebview::ios::WKWebView::WKWebView;
#[cfg(target_os = "macos")]
use objc2_web_kit::WKWebView;

use crate::PageLoadEvent;

use super::class::wry_navigation_delegate::WryNavigationDelegate;

pub(crate) fn did_commit_navigation(
  this: &WryNavigationDelegate,
  webview: &WKWebView,
  _navigation: &WKNavigation,
) {
  unsafe {
    // Call on_load_handler
    if let Some(on_page_load) = &this.ivars().on_page_load_handler {
      // Iron patch: which navigation commits, readable by the handler (`crate::committing_navigation`).
      super::NAV_COMMIT.with(|c| c.set(_navigation as *const WKNavigation as usize));
      on_page_load(PageLoadEvent::Started);
      super::NAV_COMMIT.with(|c| c.set(0));
    }

    // Inject scripts
    let mut pending_scripts = this.ivars().pending_scripts.lock().unwrap();
    if let Some(scripts) = &*pending_scripts {
      for script in scripts {
        #[cfg(feature = "tracing")]
        let handler = block2::RcBlock::new(
          |_val: *mut objc2::runtime::AnyObject, err: *mut objc2_foundation::NSError| {
            if !err.is_null() {
              let description = (*err).localizedDescription().to_string();
              tracing::debug!("Exception during script eval: {description}");
            }
          },
        );
        #[cfg(feature = "tracing")]
        let handler = Some(&*handler);
        #[cfg(not(feature = "tracing"))]
        let handler = None;

        webview.evaluateJavaScript_completionHandler(&NSString::from_str(script), handler);
      }
      *pending_scripts = None;
    }
  }
}

pub(crate) fn did_finish_navigation(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
  _navigation: &WKNavigation,
) {
  if let Some(on_page_load) = &this.ivars().on_page_load_handler {
    on_page_load(PageLoadEvent::Finished);
  }
}

// Navigation handler
pub(crate) fn navigation_policy(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
  action: &WKNavigationAction,
  handler: &block2::Block<dyn Fn(WKNavigationActionPolicy)>,
) {
  unsafe {
    // <https://developer.apple.com/documentation/webkit/wknavigationaction/shouldperformdownload>
    // Available: macOS 11.3+, iOS 14.5+
    let can_download = action.respondsToSelector(objc2::sel!(shouldPerformDownload));
    let should_download: bool = if can_download {
      action.shouldPerformDownload()
    } else {
      false
    };
    let request = action.request();
    // The request URL is nullable: a navigation with no URL cannot be
    // evaluated against the navigation policy, so cancel it.
    let Some(url) = request.URL().and_then(|url| url.absoluteString()) else {
      (*handler).call((WKNavigationActionPolicy::Cancel,));
      return;
    };

    if should_download {
      let has_download_handler = this.ivars().has_download_handler;
      if has_download_handler {
        (*handler).call((WKNavigationActionPolicy::Download,));
      } else {
        (*handler).call((WKNavigationActionPolicy::Cancel,));
      }
    } else {
      let function = &this.ivars().navigation_policy_function;
      // Iron patch: a form sent again (a reload or Back onto a POST result), readable by the
      // function (`crate::navigation_resubmits`). Written on every call, so it never goes stale.
      let kind = action.navigationType();
      let post = request
        .HTTPMethod()
        .is_some_and(|m| m.to_string().eq_ignore_ascii_case("POST"));
      let resubmit = kind == WKNavigationType::FormResubmitted
        || (post && (kind == WKNavigationType::BackForward || kind == WKNavigationType::Reload));
      // Iron patch: the top frame or a sub frame (`crate::navigation_main_frame`).
      let main = action.targetFrame().map_or(true, |f| f.isMainFrame());
      super::NAV_MAIN.with(|c| c.set(main));
      super::NAV_RESUBMIT.with(|c| c.set(resubmit));
      // Iron patch: a Back or Forward (`crate::navigation_history`).
      super::NAV_HISTORY.with(|c| c.set(kind == WKNavigationType::BackForward));
      // Iron patch: a link was followed (`crate::navigation_link_activated`).
      super::NAV_LINK.with(|c| c.set(kind == WKNavigationType::LinkActivated));
      // Iron patch: the modifier keys and button of the action itself (`crate::navigation_click`).
      super::NAV_CLICK.with(|c| c.set((action.modifierFlags().0, action.buttonNumber())));
      // Iron patch: the frame that asked for this navigation (`crate::navigation_source`).
      let source = action.sourceFrame().map(|f| {
        let o = f.securityOrigin();
        crate::NewWindowSource {
          main_frame: f.isMainFrame(),
          scheme: o.protocol().to_string(),
          host: o.host().to_string(),
          port: o.port(),
          same_view: f.webView().is_some_and(|w| std::ptr::eq(objc2::rc::Retained::as_ptr(&w), _webview)),
        }
      });
      super::NAV_SOURCE.with(|s| *s.borrow_mut() = source);
      let allow = function(url.to_string());
      super::NAV_SOURCE.with(|s| *s.borrow_mut() = None);
      super::NAV_LINK.with(|c| c.set(false));
      super::NAV_CLICK.with(|c| c.set((0, 0)));
      super::NAV_HISTORY.with(|c| c.set(false));
      super::NAV_RESUBMIT.with(|c| c.set(false));
      super::NAV_MAIN.with(|c| c.set(true));
      match allow {
        true => (*handler).call((WKNavigationActionPolicy::Allow,)),
        false => (*handler).call((WKNavigationActionPolicy::Cancel,)),
      };
    }
  }
}

// Navigation handler
pub(crate) fn navigation_policy_response(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
  response: &WKNavigationResponse,
  handler: &block2::Block<dyn Fn(WKNavigationResponsePolicy)>,
) {
  unsafe {
    let can_show_mime_type = response.canShowMIMEType();

    // WebKit leaves `Content-Disposition: attachment` to the client and commits a
    // displayable attachment (PDF, image, text...) as a page otherwise, which shows
    // up blank. Download it instead, as browsers and the other backends do.
    if !can_show_mime_type || is_attachment(&response.response()) {
      let has_download_handler = this.ivars().has_download_handler;
      if has_download_handler {
        (*handler).call((WKNavigationResponsePolicy::Download,));
        return;
      }
    }

    (*handler).call((WKNavigationResponsePolicy::Allow,));
  }
}

/// Whether the response is an HTTP response with `Content-Disposition: attachment`.
fn is_attachment(response: &NSURLResponse) -> bool {
  let Some(response) = response.downcast_ref::<NSHTTPURLResponse>() else {
    return false;
  };
  // `valueForHTTPHeaderField:` needs macOS 10.15 / iOS 13, so search `allHeaderFields` manually.
  // The URL loading system should normalize the header name but the NSDictionary look-up is also
  // case-insensitive in obj-c so this matches content-type and Content-Type alike anyway.
  let headers = response.allHeaderFields();
  headers
    .valueForKey(ns_string!("Content-Disposition"))
    .and_then(|value| value.downcast::<NSString>().ok())
    .is_some_and(|disposition| {
      disposition
        .to_string()
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
    })
}

pub(crate) fn web_content_process_did_terminate(
  this: &WryNavigationDelegate,
  _webview: &WKWebView,
) {
  if let Some(on_web_content_process_terminate) =
    &this.ivars().on_web_content_process_terminate_handler
  {
    on_web_content_process_terminate();
  }
}
