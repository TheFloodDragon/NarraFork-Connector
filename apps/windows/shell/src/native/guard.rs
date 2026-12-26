use super::{NativeEvent, State, platform::string};
use std::rc::Rc;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::Foundation::E_POINTER,
    core::{Interface, Result, w},
};
use zeroize::Zeroizing;

// WebView2 uses the same drop target for external input and HTML5 drags within NF,
// including Dockview tabs. Only interactive panes may accept drops.
pub(super) fn set_drop_target(c: &ICoreWebView2Controller, enabled: bool) -> Result<()> {
    unsafe {
        c.cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(enabled)
    }
}

pub(super) fn install(
    owner: &Rc<State>,
    c: &ICoreWebView2Controller,
    core: &ICoreWebView2,
    env: &ICoreWebView2Environment,
) -> Result<()> {
    // Before the first remote navigation, every required interface, setting and registration
    // must succeed. Runtime feature gaps never turn into permissive defaults.
    unsafe {
        let layout = c.cast::<ICoreWebView2Controller3>()?;
        layout.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
        layout.SetShouldDetectMonitorScaleChanges(true)?;
        set_drop_target(c, false)?;
        let st = core.Settings()?;
        st.SetIsWebMessageEnabled(false)?;
        st.SetAreHostObjectsAllowed(false)?;
        st.SetAreDevToolsEnabled(false)?;
        st.SetAreDefaultContextMenusEnabled(false)?;
        st.SetIsStatusBarEnabled(false)?;
        st.SetIsBuiltInErrorPageEnabled(false)?;
        st.cast::<ICoreWebView2Settings3>()?
            .SetAreBrowserAcceleratorKeysEnabled(false)?;
        st.cast::<ICoreWebView2Settings8>()?
            .SetIsReputationCheckingRequired(true)?;
        let mut token = 0;
        // Same-window NavigationStarting has no OriginalSourceFrameInfo. Do not attribute
        // a subframe targeting _top to the main document. NewWindow uses actual frame IDs.
        let frames = Rc::new(std::cell::Cell::new(0usize));
        let children = frames.clone();
        core.cast::<ICoreWebView2_4>()?.add_FrameCreated(
            &FrameCreatedEventHandler::create(Box::new(move |_, args| {
                children.set(children.get().saturating_add(1));
                let count = children.clone();
                // Failure to observe destruction intentionally leaves this path closed.
                args.ok_or(E_POINTER)?.Frame()?.add_Destroyed(
                    &FrameDestroyedEventHandler::create(Box::new(move |_, _| {
                        count.set(count.get().saturating_sub(1));
                        Ok(())
                    })),
                    &mut 0,
                )
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                let a = args.ok_or(E_POINTER)?;
                let target = string(|p| a.Uri(p)).ok();
                let owner = ticket
                    .upgrade()
                    .filter(|t| !t.closed.get() && t.navigated.get());
                if let Some(t) = owner
                    .as_ref()
                    .filter(|t| target.as_deref().is_some_and(|s| t.mount.document(s)))
                {
                    t.doc.set(t.doc.get().saturating_add(1));
                    let mut navigation = 0;
                    t.sound
                        .reset(a.NavigationId(&mut navigation).ok().map(|_| navigation));
                    super::popup::cancel(t);
                    super::save::cancel(t);
                } else {
                    if frames.get() == 0
                        && let Some(t) = &owner
                        && super::save::ticket_navigation(t, sender.as_ref(), &a)?
                    {
                        return Ok(());
                    }
                    // Cancel before looking at a shell handoff: never load this URL in the remote profile.
                    a.SetCancel(true)?;
                    if let (Some(t), Some(raw), Some(sender)) = (owner, target, sender)
                        && t.interactive()
                    {
                        let (mut user, mut redirect) = (
                            windows::core::BOOL::default(),
                            windows::core::BOOL::default(),
                        );
                        if frames.get() == 0
                            && a.IsUserInitiated(&mut user).is_ok()
                            && user.as_bool()
                            && a.IsRedirected(&mut redirect).is_ok()
                            && !redirect.as_bool()
                            && let Ok(source) = string(|p| sender.Source(p))
                        {
                            super::desktop::offer(&t, source, &raw);
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        core.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let allowed = ticket.upgrade().is_some_and(|t| {
                    !t.closed.get()
                        && t.navigated.get()
                        && string(|p| a.Uri(p)).is_ok_and(|s| t.mount.frame_document(&s))
                });
                if !allowed {
                    a.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                let args = args.ok_or(E_POINTER)?;
                if let Some(owner) = ticket.upgrade() {
                    super::popup::request(&owner, sender, args)
                } else {
                    args.SetHandled(true)
                }
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        core.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                if let Some(t) = ticket.upgrade().filter(|t| !t.closed.get() && !t.is_warm()) {
                    t.close();
                    (t.notify)(NativeEvent::CloseRequested);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        let mut seen_document = false;
        core.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(t) = ticket.upgrade().filter(|t| !t.closed.get()) {
                    let url = sender.and_then(|v| string(|p| v.Source(p)).ok());
                    if url
                        .as_deref()
                        .is_some_and(|s| t.navigated.get() && t.mount.document(s))
                    {
                        seen_document = true;
                    } else if seen_document || url.as_deref() != Some("about:blank") {
                        t.fail("NATIVE_UNTRUSTED_DOCUMENT");
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let ticket = Rc::downgrade(owner);
        core.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                let known = args.is_some_and(|a| a.ProcessFailedKind(&mut kind).is_ok());
                // GPU/utility crashes and temporary hangs do not revoke the document or
                // its sandbox. Do not close every sibling tab and discard its draft.
                if terminal_failure(known.then_some(kind))
                    && let Some(t) = ticket.upgrade()
                {
                    t.fail("RUNTIME_PROCESS_FAILED");
                }
                Ok(())
            })),
            &mut token,
        )?;
        // A profile may already contain a notification grant. Never let a page or
        // service worker bypass the native, policy-checked outbox, even on a visible tab.
        core.cast::<ICoreWebView2_24>()?.add_NotificationReceived(
            &NotificationReceivedEventHandler::create(Box::new(|_, args| {
                args.ok_or(E_POINTER)?.SetHandled(true)
            })),
            &mut token,
        )?;
        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, a| {
                let a = a.ok_or(E_POINTER)?;
                a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                a.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?
                    .SetSavesInProfile(false)
            })),
            &mut token,
        )?;
        core.cast::<ICoreWebView2_5>()?
            .add_ClientCertificateRequested(
                &ClientCertificateRequestedEventHandler::create(Box::new(|_, a| {
                    a.ok_or(E_POINTER)?.SetCancel(true)
                })),
                &mut token,
            )?;
        let ticket = Rc::downgrade(owner);
        let mut attempts = 0;
        core.cast::<ICoreWebView2_10>()?
            .add_BasicAuthenticationRequested(
                &BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, a| {
                    let a = a.ok_or(E_POINTER)?;
                    a.SetCancel(true)?;
                    let Some(t) = ticket
                        .upgrade()
                        .filter(|t| !t.closed.get() && t.allowed.get() && t.navigated.get())
                    else {
                        return Ok(());
                    };
                    if let Some(auth) = &t.proxy_auth {
                        let uri = string(|p| a.Uri(p))?;
                        let challenge = string(|p| a.Challenge(p))?;
                        if attempts < 3 && auth.accepts_challenge(&uri, &challenge) {
                            attempts += 1;
                            let pair = &auth.credentials;
                            let username = Zeroizing::new(
                                pair.username()
                                    .encode_utf16()
                                    .chain(Some(0))
                                    .collect::<Vec<_>>(),
                            );
                            let password = Zeroizing::new(
                                pair.password()
                                    .encode_utf16()
                                    .chain(Some(0))
                                    .collect::<Vec<_>>(),
                            );
                            let response = a.Response()?;
                            response.SetUserName(windows::core::PCWSTR(username.as_ptr()))?;
                            response.SetPassword(windows::core::PCWSTR(password.as_ptr()))?;
                            a.SetCancel(false)?;
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        core.cast::<ICoreWebView2_14>()?
            .add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, a| {
                    a.ok_or(E_POINTER)?
                        .SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)
                })),
                &mut token,
            )?;
        core.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, a| {
                    a.ok_or(E_POINTER)?.SetCancel(true)
                })),
                &mut token,
            )?;
        core.cast::<ICoreWebView2_27>()?.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(Box::new(|_, a| {
                a.ok_or(E_POINTER)?.SetCancel(true)
            })),
            &mut token,
        )?;
    }
    // NewWindow replaces the backing contents; its resource handler must be added afterwards.
    if owner.popup.borrow().is_none() {
        resources(owner, core, env)?;
    }
    super::shortcuts::install(owner, c, core)?;
    // Install document adapters only on the secured, mounted top document. A warm
    // page can be promoted without another navigation, so bind before first use.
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
                    super::save::install_intent(&t, &view);
                    let drag = format!(
                        "{}({})",
                        include_str!("dock_drag.js"),
                        serde_json::json!(t.mount.entry())
                    );
                    let _ = super::platform::evaluate_without_gesture(&view, &drag, |_| {});
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    super::session::install(owner, core)?;
    // A zoom readout is optional and never changes bounds or owns a controller reference.
    let weak = Rc::downgrade(owner);
    let zoom = ZoomFactorChangedEventHandler::create(Box::new(move |_, _| {
        let Some(t) = weak.upgrade().filter(|t| t.interactive()) else {
            return Ok(());
        };
        let Some(controller) = t.current() else {
            return Ok(());
        };
        let mut factor = 0.0;
        if unsafe { controller.ZoomFactor(&mut factor) }.is_ok()
            && factor.is_finite()
            && factor > 0.0
        {
            (t.notify)(NativeEvent::ZoomChanged(factor));
        }
        Ok(())
    }));
    let _ = unsafe { c.add_ZoomFactorChanged(&zoom, &mut 0) };
    // Optional cooperation must never prevent an old page from opening.
    let _ = super::sound_owner::install(owner, core);
    downloads(owner, core)
}

pub(super) fn suppress_warm_dialogs(core: &ICoreWebView2) -> super::platform::Result<()> {
    unsafe {
        core.Settings()
            .and_then(|s| s.SetAreDefaultScriptDialogsEnabled(false))
            .and_then(|_| {
                // Return without accepting, with no UI or deferred handoff.
                core.add_ScriptDialogOpening(
                    &ScriptDialogOpeningEventHandler::create(Box::new(|_, _| Ok(()))),
                    &mut 0,
                )
            })
    }
    .map_err(|_| "RUNTIME_WARM_DIALOG_POLICY_FAILED")
}

pub(super) fn restore_script_dialogs(core: &ICoreWebView2) -> super::platform::Result<()> {
    // WebView2 applies this setting on the next top-level navigation. Do not reload
    // the adopted document or show any dialog that was requested before adoption.
    unsafe {
        core.Settings()
            .and_then(|s| s.SetAreDefaultScriptDialogsEnabled(true))
    }
    .map_err(|_| "RUNTIME_WARM_DIALOG_POLICY_FAILED")
}

fn terminal_failure(kind: Option<COREWEBVIEW2_PROCESS_FAILED_KIND>) -> bool {
    !matches!(
        kind,
        Some(
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED
                | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
                | COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED
        )
    )
}

#[cfg(test)]
#[test]
fn only_terminal_failures_close_the_controller() {
    assert!(terminal_failure(None));
    assert!(terminal_failure(Some(
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
    )));
    assert!(terminal_failure(Some(
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
    )));
    assert!(!terminal_failure(Some(
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED
    )));
    assert!(!terminal_failure(Some(
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
    )));
}

pub(super) fn resources(
    owner: &Rc<State>,
    core: &ICoreWebView2,
    env: &ICoreWebView2Environment,
) -> Result<()> {
    // A popup replaces its underlying contents. Install the ticket firewall here, with
    // the normal all-source-kinds filter, after SetNewWindow and before allowing the page.
    super::save::guard_requests(owner, core, env)?;
    let ticket = Rc::downgrade(owner);
    unsafe {
        // One immutable empty denial response. Never read a request body/header or fetch a URL.
        let denied = env.CreateWebResourceResponse(None, 403, w!("Forbidden"),
            w!("Cache-Control: no-store\r\nContent-Type: text/plain\r\nContent-Length: 0\r\nX-Content-Type-Options: nosniff"))?;
        core.cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                let t = ticket.upgrade();
                let allowed = t.as_ref().is_some_and(|t| {
                    !t.closed.get()
                        && t.navigated.get()
                        && a.ResourceContext(&mut ctx).is_ok()
                        && a.Request().is_ok_and(|request| {
                            string(|p| request.Uri(p)).is_ok_and(|url| {
                                // Preserve ordinary in-flight edits on tab changes, but never
                                // acknowledge new messages just because the page rendered them.
                                if !t.interactive()
                                    && !string(|p| request.Method(p)).is_ok_and(|method| {
                                        super::activity::background_method(&method)
                                    })
                                    && t.mount.marks_read(&url)
                                {
                                    return false;
                                }
                                if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                                    // The network event includes subdocuments, whose URLs need not
                                    // be SPA routes. NavigationStarting separately gates the top frame.
                                    return t.mount.frame_document(&url);
                                }
                                if t.mount.resource(
                                    &url,
                                    ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET,
                                ) {
                                    return true;
                                }
                                // Object URLs keep the creator origin; worker/script execution
                                // remains subject to the original document's CSP and sandbox.
                                t.mount.blob(&url)
                            })
                        })
                });
                if !allowed && let Err(error) = a.SetResponse(&denied) {
                    if let Some(t) = t {
                        t.fail("RUNTIME_RESOURCE_POLICY_FAILED");
                    }
                    return Err(error);
                }
                Ok(())
            })),
            &mut 0,
        )
    }
}

fn downloads(owner: &Rc<State>, core: &ICoreWebView2) -> Result<()> {
    let ticket = Rc::downgrade(owner);
    unsafe {
        core.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |sender, args| {
                let a = args.ok_or(E_POINTER)?;
                if let Err(e) = a.SetCancel(true) {
                    if let Some(t) = ticket.upgrade() {
                        t.fail("DOWNLOAD_CANCEL_FAILED");
                    }
                    return Err(e);
                }
                a.SetHandled(true)?;
                let Some(t) = ticket.upgrade().filter(|t| t.interactive()) else {
                    return Ok(());
                };
                if !sender
                    .and_then(|s| string(|p| s.Source(p)).ok())
                    .is_some_and(|s| t.mount.document(&s))
                {
                    return Ok(());
                }
                // Only the existing origin-bound Blob may use this operation. HTTP tickets
                // use the pre-request firewall; never reopen a DownloadStarting URI.
                let operation = a.DownloadOperation()?;
                super::save::start(&t, a, operation)
            })),
            &mut 0,
        )
    }
}
