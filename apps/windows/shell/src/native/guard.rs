use super::{NativeEvent, State, platform::string};
use std::rc::Rc;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::Foundation::E_POINTER,
    core::{Interface, Result, w},
};
use zeroize::Zeroizing;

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
        c.cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(false)?;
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
        let ticket = Rc::downgrade(owner);
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let allowed = ticket.upgrade().is_some_and(|t| {
                    !t.closed.get()
                        && t.navigated.get()
                        && string(|p| a.Uri(p)).is_ok_and(|s| t.mount.document(&s))
                });
                if !allowed {
                    a.SetCancel(true)?;
                } else if let Some(t) = ticket.upgrade() {
                    t.doc.set(t.doc.get().saturating_add(1));
                    // Complete an old window.open before the new document starts executing.
                    super::popup::cancel(&t);
                    super::save::cancel(&t);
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
                if let Some(t) = ticket.upgrade().filter(|t| !t.closed.get()) {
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
            &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                if let Some(t) = ticket.upgrade() {
                    t.fail("RUNTIME_PROCESS_FAILED");
                }
                Ok(())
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
    downloads(owner, core)
}

pub(super) fn resources(
    owner: &Rc<State>,
    core: &ICoreWebView2,
    env: &ICoreWebView2Environment,
) -> Result<()> {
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
                        && a.Request()
                            .and_then(|r| string(|p| r.Uri(p)))
                            .is_ok_and(|url| {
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
                a.SetCancel(true)?;
                let Some(t) = ticket
                    .upgrade()
                    .filter(|t| !t.closed.get() && t.navigated.get() && t.visible_bounds())
                else {
                    return Ok(());
                };
                if !sender
                    .and_then(|s| string(|p| s.Source(p)).ok())
                    .is_some_and(|s| t.mount.document(&s))
                {
                    return Ok(());
                }
                let operation = a.DownloadOperation()?;
                // Straight HTTP downloads can reissue Range/restart requests after interruption, per
                // ICoreWebView2DownloadOperation::CanResume. Only a Blob already owned by this exact
                // origin is eligible; never fetch a ticket, read bytes, or hand an address to the OS.
                if !string(|p| operation.Uri(p)).is_ok_and(|s| t.mount.blob(&s)) {
                    return Ok(());
                }
                let mime = string(|p| operation.MimeType(p))?;
                if matches!(
                    mime.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "text/html" | "application/xhtml+xml"
                ) {
                    return Ok(());
                }
                let mut tracked = t.downloads.borrow_mut();
                tracked.retain(|d| {
                    let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                    d.State(&mut state).is_err() || state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
                });
                if tracked.len() >= 4 {
                    return Ok(());
                }
                drop(tracked);
                super::save::start(&t, a, operation)
            })),
            &mut 0,
        )
    }
}
