//! Only WebView2's real main-frame identity may authorize a Blob with child frames present.
//! A page acknowledgement is not authority; it just resumes the original Blob operation.
use super::*;
use webview2_com::DOMContentLoadedEventHandler;
use windows::core::Interface;
use zeroize::Zeroizing;

const PERMIT_TIME: Duration = Duration::from_secs(10);
const MAX_PERMITS: usize = 4;

#[derive(Default)]
pub(in crate::native) struct Intents {
    adapter: RefCell<Option<Adapter>>,
    permits: RefCell<Vec<Permit>>,
}

impl Intents {
    pub(super) fn managed(&self) -> bool {
        self.adapter.borrow().is_some()
    }
}

struct Adapter {
    epoch: u64,
    key: String,
    ready: bool,
}

struct Permit {
    id: u128,
    epoch: u64,
    source: String,
    uri: String,
    created: Instant,
    timer: usize,
}

thread_local! {
    static STARTS: RefCell<BTreeMap<usize, (Weak<State>, u128)>> = const { RefCell::new(BTreeMap::new()) };
}

impl Drop for Permit {
    fn drop(&mut self) {
        if self.timer != 0 {
            unsafe {
                let _ = KillTimer(None, self.timer);
            }
            STARTS.with(|starts| {
                starts.borrow_mut().remove(&self.timer);
            });
        }
    }
}

unsafe extern "system" fn start_timeout(_: HWND, _: u32, timer: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, timer);
    }
    let start = STARTS.with(|starts| starts.borrow_mut().remove(&timer));
    let Some((owner, id)) = start else {
        return;
    };
    let Some(t) = owner.upgrade() else {
        return;
    };
    let permit = {
        let mut permits = t.download_intents.permits.borrow_mut();
        permits
            .iter()
            .position(|p| p.id == id)
            .map(|index| permits.remove(index))
    };
    if let Some(permit) = permit {
        pin(&t, &permit.uri).release();
        if t.interactive() && current(&t, permit.epoch) {
            failed_intent(&t, "DOWNLOAD_TIMEOUT");
        }
    }
}

impl Permit {
    fn current(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.created.elapsed() < PERMIT_TIME
    }
    fn matches(&self, epoch: u64, source: Option<&str>, uri: &str) -> bool {
        self.current(epoch) && source == Some(self.source.as_str()) && self.uri == uri
    }
}

// One native operation owns the page-side object-URL pin across the save picker and
// transfer. This contains no bytes and is never serialized into the manager record.
pub(super) struct BlobPin {
    owner: Weak<State>,
    epoch: u64,
    uri: String,
    released: Cell<bool>,
}

pub(super) fn pin(owner: &Rc<State>, uri: &str) -> Rc<BlobPin> {
    Rc::new(BlobPin {
        owner: Rc::downgrade(owner),
        epoch: owner.doc.get(),
        uri: uri.to_owned(),
        released: Cell::new(false),
    })
}

impl BlobPin {
    pub(super) fn hold(&self) {
        self.invoke("hold");
    }
    pub(super) fn release(&self) {
        if !self.released.replace(true) {
            self.invoke("release");
        }
    }
    fn invoke(&self, method: &'static str) {
        let Some(t) = self
            .owner
            .upgrade()
            .filter(|t| !t.closed.get() && t.doc.get() == self.epoch)
        else {
            return;
        };
        let key = t
            .download_intents
            .adapter
            .borrow()
            .as_ref()
            .filter(|a| a.epoch == self.epoch)
            .map(|a| a.key.clone());
        let Some((key, core)) = key.zip(t.current().and_then(|c| unsafe { c.CoreWebView2().ok() }))
        else {
            return;
        };
        let script = format!(
            "(()=>{{const a=window[{}],m={};return a&&typeof a[m]==='function'?a[m]({}):0;}})()",
            serde_json::json!(key),
            serde_json::json!(method),
            serde_json::json!(self.uri)
        );
        let _ = super::super::platform::evaluate_without_gesture(&core, &script, |_| {});
    }
}

impl Drop for BlobPin {
    fn drop(&mut self) {
        self.release();
    }
}

pub(in crate::native) fn install(owner: &Rc<State>, core: &ICoreWebView2) -> Result<()> {
    let weak = Rc::downgrade(owner);
    unsafe {
        core.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(move |view, _| {
                if let (Some(t), Some(view)) = (weak.upgrade(), view)
                    && t.allowed.get()
                    && t.secured.get()
                    && t.navigated.get()
                    && !t.closed.get()
                    && string(|p| view.Source(p)).is_ok_and(|s| t.mount.document(&s))
                {
                    install_document(&t, &view);
                }
                Ok(())
            })),
            &mut 0,
        )
    }
}

fn install_document(t: &Rc<State>, view: &ICoreWebView2) {
    let epoch = t.doc.get();
    let key = format!("__nfDownload_{}", uuid::Uuid::new_v4().simple());
    let script = format!(
        "{}({},{})",
        include_str!("../download_intent.js"),
        serde_json::json!(t.mount.entry()),
        serde_json::json!(key)
    );
    t.download_intents.permits.borrow_mut().clear();
    t.download_intents.adapter.replace(Some(Adapter {
        epoch,
        key: key.clone(),
        ready: false,
    }));
    let weak = Rc::downgrade(t);
    let result = super::super::platform::evaluate_without_gesture(view, &script, move |receipt| {
        let Some(t) = weak
            .upgrade()
            .filter(|t| !t.closed.get() && t.doc.get() == epoch)
        else {
            return;
        };
        let matching = {
            let mut adapter = t.download_intents.adapter.borrow_mut();
            if let Some(adapter) = adapter
                .as_mut()
                .filter(|a| a.epoch == epoch && a.key == key)
            {
                adapter.ready = receipt & 2 != 0;
                true
            } else {
                false
            }
        };
        if matching && receipt != 7 {
            // Never let a swallowed picker permission look like user cancellation.
            failed_intent(&t, "DOWNLOAD_ADAPTER_UNAVAILABLE");
        }
    });
    if result.is_err() {
        failed_intent(&t, "DOWNLOAD_ADAPTER_UNAVAILABLE");
    }
}

// popup::request has already SetHandled(true), so this never creates a window or GET.
pub(in crate::native) fn blob_window(
    t: &Rc<State>,
    sender: &ICoreWebView2,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<bool> {
    let target = Zeroizing::new(string(|p| unsafe { args.Uri(p) })?);
    let Some(raw) = target.strip_prefix("about:blank#nf-download=") else {
        return Ok(false);
    };
    // The fixed, local handshake is never navigated. It cannot encode HTTP URLs or
    // bytes; only an exact current-origin Chromium Blob UUID is admissible.
    if !t.mount.blob(raw) {
        return Ok(true);
    }
    let uri = Zeroizing::new(raw.to_owned());
    let epoch = t.doc.get();
    let source = super::super::popup::top_source(t, sender, args)
        .ok()
        .flatten();
    let key = t
        .download_intents
        .adapter
        .borrow()
        .as_ref()
        .filter(|a| a.ready && a.epoch == epoch)
        .map(|a| a.key.clone());
    let (Some(source), Some(key)) = (source, key) else {
        if t.interactive() && authorized(t) {
            failed_intent(t, "DOWNLOAD_UNVERIFIED_SOURCE");
        }
        return Ok(true);
    };
    if !current(t, epoch) {
        return Ok(true);
    }
    let id = uuid::Uuid::new_v4().as_u128();
    {
        let mut permits = t.download_intents.permits.borrow_mut();
        permits.retain(|p| p.current(epoch));
        if permits.len() >= MAX_PERMITS || permits.iter().any(|p| p.uri == uri.as_str()) {
            drop(permits);
            failed_intent(t, "DOWNLOAD_BUSY");
            return Ok(true);
        }
        let timer =
            unsafe { SetTimer(None, 0, PERMIT_TIME.as_millis() as u32, Some(start_timeout)) };
        if timer == 0 {
            drop(permits);
            pin(t, &uri).release();
            failed_intent(t, "DOWNLOAD_ADAPTER_UNAVAILABLE");
            return Ok(true);
        }
        STARTS.with(|starts| {
            starts.borrow_mut().insert(timer, (Rc::downgrade(t), id));
        });
        permits.push(Permit {
            id,
            epoch,
            source,
            uri: uri.to_string(),
            created: Instant::now(),
            timer,
        });
    }
    let script = format!(
        "(()=>{{const a=window[{}];return a&&typeof a.resume==='function'?a.resume({}):0;}})()",
        serde_json::json!(key),
        serde_json::json!(uri.as_str())
    );
    let weak = Rc::downgrade(t);
    let result =
        super::super::platform::evaluate_without_gesture(sender, &script, move |receipt| {
            if receipt == 1 {
                return;
            }
            if let Some(t) = weak.upgrade().filter(|t| current(t, epoch)) {
                t.download_intents
                    .permits
                    .borrow_mut()
                    .retain(|p| p.id != id);
                if receipt != 2 {
                    failed_intent(&t, "DOWNLOAD_ADAPTER_UNAVAILABLE");
                }
            }
        });
    if result.is_err() {
        t.download_intents
            .permits
            .borrow_mut()
            .retain(|p| p.id != id);
        failed_intent(&t, "DOWNLOAD_ADAPTER_UNAVAILABLE");
    }
    Ok(true)
}

pub(super) fn consume(t: &State, uri: &str) -> bool {
    let epoch = t.doc.get();
    if !current(t, epoch) {
        return false;
    }
    let source = t.current().and_then(|c| unsafe {
        c.CoreWebView2()
            .ok()
            .and_then(|core| string(|p| core.Source(p)).ok())
    });
    let mut permits = t.download_intents.permits.borrow_mut();
    permits.retain(|p| p.current(epoch));
    let Some(index) = permits.iter().position(|p| p.uri == uri) else {
        return false;
    };
    // Consume even a stale-source attempt, removing its timeout too. An adapter-owned
    // operation must not regain authority through the uninstrumented no-frame fallback.
    let permit = permits.remove(index);
    permit.matches(epoch, source.as_deref(), uri)
}

pub(super) fn cancel(t: &State) {
    t.download_intents.permits.borrow_mut().clear();
    if t.closed.get() {
        t.download_intents.adapter.borrow_mut().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_adapter_does_not_reenable_the_legacy_blob_fallback() {
        let intents = Intents::default();
        assert!(!intents.managed());
        intents.adapter.replace(Some(Adapter {
            epoch: 1,
            key: "fixture".into(),
            ready: false,
        }));
        assert!(intents.managed());
        intents.adapter.borrow_mut().as_mut().unwrap().ready = true;
        assert!(intents.managed());
    }

    #[test]
    fn a_blob_permit_is_bound_to_its_exact_document_uri_epoch_and_deadline() {
        let mut permit = Permit {
            id: 1,
            epoch: 4,
            source: "https://fixture.invalid/nf/settings/security".into(),
            uri: "blob:https://fixture.invalid/00000000-0000-4000-8000-000000000001".into(),
            created: Instant::now(),
            timer: 0,
        };
        assert!(permit.matches(4, Some(&permit.source), &permit.uri));
        assert!(!permit.matches(5, Some(&permit.source), &permit.uri));
        assert!(!permit.matches(4, None, &permit.uri));
        assert!(!permit.matches(
            4,
            Some("https://fixture.invalid/nf/settings/usage"),
            &permit.uri
        ));
        assert!(!permit.matches(
            4,
            Some(&permit.source),
            "blob:https://fixture.invalid/00000000-0000-4000-8000-000000000002"
        ));
        permit.created = Instant::now() - PERMIT_TIME - Duration::from_millis(1);
        assert!(!permit.matches(4, Some(&permit.source), &permit.uri));
    }
}
