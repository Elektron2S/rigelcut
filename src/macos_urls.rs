use std::cell::RefCell;

use eframe::egui::Context;
use objc2::{MainThreadMarker, define_class, msg_send, rc::Retained, sel};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSObject};
use winit::event_loop::EventLoop;

use crate::ipc::{Msg, parse_url};

const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

thread_local! {
    static URL_REQUESTS: RefCell<(Vec<Msg>, Option<Context>)> = const { RefCell::new((Vec::new(), None)) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = objc2::MainThreadOnly]
    struct UrlHandler;

    impl UrlHandler {
        #[unsafe(method(handleUrl:reply:))]
        fn handle_url(&self, event: &NSAppleEventDescriptor, _reply: Option<&NSAppleEventDescriptor>) {
            let Some(url) = event.paramDescriptorForKeyword(DIRECT_OBJECT).and_then(|value| value.stringValue()) else {
                return;
            };
            if let Some(msg) = parse_url(&url.to_string()) {
                let ctx = URL_REQUESTS.with_borrow_mut(|(requests, ctx)| {
                    requests.push(msg);
                    ctx.clone()
                });
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            }
        }
    }
);

pub fn take_requests(ctx: &Context) -> Vec<Msg> {
    URL_REQUESTS.with_borrow_mut(|(requests, repaint)| {
        if repaint.is_none() {
            *repaint = Some(ctx.clone());
        }
        std::mem::take(requests)
    })
}

pub fn run(options: eframe::NativeOptions, create: eframe::AppCreator<'_>) -> eframe::Result {
    let event_loop = EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    let mtm = MainThreadMarker::new().expect("the event loop runs on the main thread");
    let handler: Retained<UrlHandler> = unsafe { msg_send![super(mtm.alloc::<UrlHandler>().set_ivars(())), init] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // Register before AppKit enters its event loop so cold launches receive the URL too.
    unsafe {
        manager.setEventHandler_andSelector_forEventClass_andEventID(
            &handler, sel!(handleUrl:reply:), GET_URL, GET_URL,
        );
    }
    let mut app = eframe::create_native("RigelCut", options, create, &event_loop);
    let result = event_loop.run_app(&mut app);
    manager.removeEventHandlerForEventClass_andEventID(GET_URL, GET_URL);
    result.map_err(Into::into)
}
