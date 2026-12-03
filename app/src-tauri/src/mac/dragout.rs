// Drag a finished download out of the downloads list into Finder or another app (F5). An HTML5 drag
// in the list cannot hand over a file path, so this is a native drag source: when the list sees a
// press and a short move on a row, it asks Rust (`drag_download`, by row id only), and Rust starts an
// AppKit dragging session on the list's own view with the file's address.
//
// Only COPY is offered. The file stays where Iron kept it, so the row, its file id and its quarantine
// mark stay true; Finder's copy keeps the quarantine mark. The file is checked first by the same
// checks as Open (downloads.rs `drag_source`: the row's own folder, the same inode and birth time, the
// recorded size, not written since, still quarantined). Everything runs only while Ali drags, so it costs
// nothing at rest.
//
// The session needs a mouse event. The press that started the drag was seen by the page, not by
// AppKit's queue at this moment, so a drag event is made at the pointer's place (the button is still
// held: if it was let go meanwhile, the session simply ends at once).
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel, ClassType};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWorkspace};
use objc2_foundation::{MainThreadMarker, NSArray, NSObject, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};

static SOURCE: OnceLock<usize> = OnceLock::new();

/// NSDraggingSource's one required method: what the drop may do. Copy only (NSDragOperationCopy is 1).
extern "C-unwind" fn operation_mask(_this: *mut AnyObject, _cmd: Sel, _session: *mut AnyObject, _context: isize) -> usize {
    1
}

fn source() -> Option<Retained<AnyObject>> {
    let p = *SOURCE.get_or_init(|| {
        let Some(mut b) = ClassBuilder::new(c"IronDragOutSource", NSObject::class()) else { return 0 };
        // SAFETY: the method is "Q@:@q": NSUInteger (self, _cmd, NSDraggingSession *, NSDraggingContext).
        unsafe {
            b.add_method(sel!(draggingSession:sourceOperationMaskForDraggingContext:), operation_mask as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, isize) -> usize);
        }
        let cls = b.register();
        // SAFETY: a plain NSObject subclass; the one instance is leaked on purpose (the session holds its source weakly).
        let obj: Retained<AnyObject> = unsafe { msg_send![cls, new] };
        Retained::into_raw(obj) as usize
    });
    // SAFETY: the pointer came from `into_raw` above and is never released.
    (p != 0).then(|| unsafe { Retained::retain(p as *mut AnyObject) }).flatten()
}

/// Begin the session for `path` on the view of webview `label`. Call from a thread that is not the main one: it
/// hops to the main thread. Errors say only that the session did not start.
pub fn start(app: &AppHandle, label: &str, path: std::path::PathBuf) -> Result<(), String> {
    let w = app.get_webview(label).ok_or("no such view")?;
    w.with_webview(move |pw| {
        if begin(pw.inner() as usize, &path).is_none() {
            eprintln!("dragout: the drag did not start");
        }
    })
    .map_err(|e| e.to_string())
}

/// Main thread.
fn begin(view: usize, path: &std::path::Path) -> Option<()> {
    let mtm = MainThreadMarker::new()?;
    // SAFETY: the list's own view, live on the main thread (tauri's with_webview).
    let view: &NSView = unsafe { (view as *const NSView).as_ref() }?;
    let win = view.window()?;
    let at = win.mouseLocationOutsideOfEventStream();
    let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(NSEventType::LeftMouseDragged, at, NSEventModifierFlags::empty(), 0.0, win.windowNumber(), None, 0, 1, 1.0)?;
    let name = NSString::from_str(&path.to_string_lossy());
    let url = NSURL::fileURLWithPath(&name);
    let icon: Retained<AnyObject> = NSWorkspace::sharedWorkspace().iconForFile(&name).into();
    let local = view.convertPoint_fromView(at, None);
    let cls = AnyClass::get(c"NSDraggingItem")?;
    // SAFETY: NSDraggingItem's public API with live objects: the NSURL is its pasteboard writer, the icon its picture.
    let items = unsafe {
        let a: Allocated<AnyObject> = msg_send![cls, alloc];
        let item: Retained<AnyObject> = msg_send![a, initWithPasteboardWriter: &*url];
        let frame = NSRect::new(NSPoint::new(local.x - 24.0, local.y - 24.0), NSSize::new(48.0, 48.0));
        let _: () = msg_send![&*item, setDraggingFrame: frame, contents: &*icon];
        NSArray::from_retained_slice(&[item])
    };
    let src = source()?;
    // SAFETY: -beginDraggingSessionWithItems:event:source: on a view in a window, with the items, event and source above.
    let _session: Option<Retained<AnyObject>> = unsafe { msg_send![view, beginDraggingSessionWithItems: &*items, event: &*ev, source: &*src] };
    let _ = mtm;
    Some(())
}
