// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! WKWebView, which comes with macOS, in a view that cuts it to shape.

use std::cell::{Cell, RefCell};
use std::path::Path;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{NSResponder, NSView};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGMutablePath;
use objc2_foundation::{NSError, NSMutableURLRequest, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_quartz_core::{CACornerMask, CAShapeLayer, kCAFillRuleEvenOdd};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKContentRuleList, WKContentRuleListStore, WKFrameInfo, WKFullscreenState,
    WKMediaCaptureType, WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationResponse, WKNavigationResponsePolicy, WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};
use raw_window_handle::RawWindowHandle;

use crate::{APP, Area, News, Place, Video, is_player, may_open};

/// Keeps the page on the internet: only `https`, no plain numbers as addresses, and no names that belong to a home network.
const RULES: &str = r#"[
{"trigger":{"url-filter":"^(http|ws|ftp|file):"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://[0-9.]+(:[0-9]+)?(/|$)"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://\\["},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://[^/.:]+(:[0-9]+)?(/|$)"},"action":{"type":"block"}},
{"trigger":{"url-filter":"^[a-z]+://[^/]*\\.(local|localhost|lan|home|internal|localdomain|arpa)\\.?(:[0-9]+)?(/|$)"},"action":{"type":"block"}}
]"#;

pub fn works() -> bool {
    true
}

fn rect([x, y, w, h]: Area) -> CGRect {
    CGRect::new(CGPoint::new(x.into(), y.into()), CGSize::new(w.into(), h.into()))
}

#[derive(Default)]
struct Cut(RefCell<Vec<Area>>);

define_class!(
    // SAFETY: NSView may be a parent, and nothing here has to be cleaned up by hand.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WarblePlayerHost"]
    #[ivars = Cut]
    struct Host;

    impl Host {
        // Counts from the top, like everything else in the window.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // Clicks on what lies over the player are not for the player.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, at: CGPoint) -> *mut NSView {
            let f = self.frame();
            let (x, y) = ((at.x - f.origin.x) as f32, (at.y - f.origin.y) as f32);
            let covered = |c: &Area| x >= c[0] && y >= c[1] && x < c[0] + c[2] && y < c[1] + c[3];
            if self.ivars().0.borrow().iter().any(covered) {
                return std::ptr::null_mut();
            }
            // SAFETY: this is the same question for the parent class. What it gives belongs to the window, as here.
            unsafe { msg_send![super(self), hitTest: at] }
        }
    }
);

struct Ears {
    tell: Box<dyn Fn(News)>,
    ready: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject may be a parent, and nothing here has to be cleaned up by hand.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WarblePlayerRules"]
    #[ivars = Ears]
    struct Rules;

    unsafe impl NSObjectProtocol for Rules {}

    unsafe impl WKNavigationDelegate for Rules {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn may_go(&self, _: &WKWebView, a: &WKNavigationAction, answer: &DynBlock<dyn Fn(WKNavigationActionPolicy)>) {
            // SAFETY: these only read, on the main thread.
            let (to, main) = unsafe { (address(a), a.targetFrame().map(|f| f.isMainFrame())) };
            // Without a frame it is a new window, which the other question is for.
            let yes = match main {
                Some(true) => is_player(&to),
                Some(false) => to.starts_with("https:") || to.starts_with("about:") || to.starts_with("blob:"),
                None => true,
            };
            answer.call((if yes { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn may_show(
            &self,
            _: &WKWebView,
            r: &WKNavigationResponse,
            answer: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            // What can't be shown would be downloaded.
            // SAFETY: this only reads, on the main thread.
            let yes = unsafe { r.canShowMIMEType() };
            answer.call((if yes { WKNavigationResponsePolicy::Allow } else { WKNavigationResponsePolicy::Cancel },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, v: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().ready.set(true);
            v.setHidden(false);
            (self.ivars().tell)(News::Ready);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, e: &NSError) {
            log::warn!("the player can't load: {}", e.localizedDescription());
            (self.ivars().tell)(News::Gone);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn broke(&self, _: &WKWebView) {
            (self.ivars().tell)(News::Gone);
        }
    }

    unsafe impl WKUIDelegate for Rules {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(
            &self,
            _: &WKWebView,
            _: &WKWebViewConfiguration,
            a: &WKNavigationAction,
            _: &WKWindowFeatures,
        ) -> *mut WKWebView {
            // SAFETY: this only reads, on the main thread.
            let to = unsafe { address(a) };
            if may_open(&to) {
                (self.ivars().tell)(News::Open(to));
            }
            std::ptr::null_mut()
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn no_camera(
            &self,
            _: &WKWebView,
            _: &WKSecurityOrigin,
            _: &WKFrameInfo,
            _: WKMediaCaptureType,
            answer: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            answer.call((WKPermissionDecision::Deny,));
        }
    }
);

/// # Safety
/// Has to be called on the main thread.
unsafe fn address(a: &WKNavigationAction) -> String {
    // SAFETY: the caller sees to it.
    let u = unsafe { a.request() }.URL().and_then(|u| u.absoluteString());
    u.map(|s| s.to_string()).unwrap_or_default()
}

pub struct Player {
    parent: Retained<NSView>,
    host: Retained<Host>,
    view: Retained<WKWebView>,
    /// The view only borrows it.
    rules: Retained<Rules>,
    place: RefCell<Option<Place>>,
}

impl Player {
    pub fn open(on: RawWindowHandle, video: &Video, _: &Path, tell: Box<dyn Fn(News)>) -> Result<Self, String> {
        let RawWindowHandle::AppKit(h) = on else { return Err("this is no window of macOS".into()) };
        let main = MainThreadMarker::new().ok_or("players open on the main thread")?;
        // SAFETY: the window that gave the handle is there during this call, and from then on the view is held.
        let parent = unsafe { h.ns_view.cast::<NSView>().as_ref() }.retain();
        let start = rect([0.0, 0.0, 320.0, 180.0]);
        let rules = Rules::alloc(main).set_ivars(Ears { tell, ready: Cell::new(false) });
        // SAFETY: these start their own parent classes the way those want it.
        let (rules, host): (Retained<Rules>, Retained<Host>) = unsafe {
            (
                msg_send![super(rules), init],
                msg_send![super(Host::alloc(main).set_ivars(Cut::default())), initWithFrame: start],
            )
        };
        // SAFETY: plain calls on the main thread, with objects that are held here.
        let view = unsafe {
            let c = WKWebViewConfiguration::new(main);
            // It keeps nothing once it closes.
            c.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(main));
            // Play was already pressed, in Warble.
            c.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
            let p = c.preferences();
            p.setJavaScriptCanOpenWindowsAutomatically(false);
            p.setElementFullscreenEnabled(true);
            let v = WKWebView::initWithFrame_configuration(WKWebView::alloc(main), start, &c);
            v.setNavigationDelegate(Some(ProtocolObject::from_ref(&*rules)));
            v.setUIDelegate(Some(ProtocolObject::from_ref(&*rules)));
            v.setAllowsMagnification(false);
            v
        };
        view.setHidden(true);
        host.setHidden(true);
        host.setWantsLayer(true);
        host.setClipsToBounds(true);
        host.addSubview(&view);
        parent.addSubview(&host);
        load(main, &view, &rules, video.player())?;
        Ok(Self { parent, host, view, rules, place: RefCell::default() })
    }

    pub fn place(&self, at: Option<&Place>) {
        if self.place.borrow().as_ref() == at {
            return;
        }
        *self.place.borrow_mut() = at.cloned();
        let Some(p) = at.filter(|p| p.seen[2] >= 1.0 && p.seen[3] >= 1.0) else { return self.host.setHidden(true) };
        self.host.setFrame(rect(p.seen));
        let from = |a: &Area| [a[0] - p.seen[0], a[1] - p.seen[1], a[2], a[3]];
        // While it fills the screen, it has a window of its own.
        // SAFETY: this only reads, on the main thread.
        if unsafe { self.view.fullscreenState() } == WKFullscreenState::NotInFullscreen {
            self.view.setFrame(rect(from(&p.rect)));
        }
        let cut: Vec<Area> = p.under.iter().map(from).collect();
        if let Some(l) = self.host.layer() {
            // The corners are only round where the player itself begins, not where it is scrolled away.
            let round = if p.seen[1] <= p.rect[1] { p.round } else { 0.0 };
            l.setCornerRadius(round.into());
            l.setMaskedCorners(CACornerMask::LayerMinXMinYCorner | CACornerMask::LayerMaxXMinYCorner);
            let mask = (!cut.is_empty()).then(|| {
                let path = CGMutablePath::new();
                let all = std::iter::once([0.0, 0.0, p.seen[2], p.seen[3]]).chain(cut.iter().copied());
                for a in all {
                    // SAFETY: there is no matrix to point to.
                    unsafe { CGMutablePath::add_rect(Some(&path), std::ptr::null(), rect(a)) };
                }
                let m = CAShapeLayer::new();
                m.setPath(Some(&path));
                // SAFETY: the name of the rule is always there.
                m.setFillRule(unsafe { kCAFillRuleEvenOdd });
                m
            });
            // SAFETY: the mask is new, so it isn't in use anywhere else.
            unsafe { l.setMask(mask.as_deref().map(|m| &**m)) };
        }
        *self.host.ivars().0.borrow_mut() = cut;
        self.host.setHidden(false);
        self.view.setHidden(!self.rules.ivars().ready.get());
    }

    pub fn let_go(&self) {
        if let Some(w) = self.parent.window() {
            w.makeFirstResponder(Some(&self.parent));
        }
    }
}

/// Opens the player once the rules for its page are there.
fn load(main: MainThreadMarker, view: &Retained<WKWebView>, rules: &Retained<Rules>, to: String) -> Result<(), String> {
    let (view, rules) = (view.clone(), rules.clone());
    let done = RcBlock::new(move |list: *mut WKContentRuleList, e: *mut NSError| {
        // SAFETY: what comes back is either nothing or alive during the call, on the main thread.
        unsafe {
            let Some(list) = list.as_ref() else {
                log::warn!("the player has no rules: {:?}", e.as_ref().map(|e| e.localizedDescription().to_string()));
                return (rules.ivars().tell)(News::Gone);
            };
            // It may have been closed meanwhile.
            if view.superview().is_none() {
                return;
            }
            view.configuration().userContentController().addContentRuleList(list);
            let Some(u) = NSURL::URLWithString(&NSString::from_str(&to)) else { return };
            let r = NSMutableURLRequest::requestWithURL(&u);
            r.setValue_forHTTPHeaderField(Some(&NSString::from_str(APP)), &NSString::from_str("Referer"));
            view.loadRequest(&r);
        }
    });
    // SAFETY: the texts are copied, and the block is called on the main thread.
    unsafe {
        let store = WKContentRuleListStore::defaultStore(main).ok_or("there is no place for the player's rules")?;
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&NSString::from_str("player")),
            Some(&NSString::from_str(RULES)),
            Some(&done),
        );
    }
    Ok(())
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: plain calls on the main thread, where it was made.
        unsafe {
            self.view.stopLoading();
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
            // Ends the sound at once, even if something in the engine still holds on to the page.
            let blank = NSString::from_str("");
            self.view.loadHTMLString_baseURL(&blank, None);
        }
        self.view.removeFromSuperview();
        self.host.removeFromSuperview();
    }
}
