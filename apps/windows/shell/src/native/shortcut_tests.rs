use super::*;

fn defaults() -> [String; 6] {
    [
        "Ctrl+S",
        "Ctrl+F",
        "Ctrl+Tab",
        "Ctrl+Shift+Tab",
        "Ctrl+W",
        "Ctrl+J",
    ]
    .map(str::to_owned)
}

#[test]
fn no_keyboard_adapter_on_login_and_oauth_even_with_a_query_or_submount() {
    let base = "https://fixture.invalid/nf/";
    for path in [
        "login",
        "login/?next=home",
        "oauth/authorize?client_id=fake",
        "settings/providers/tokendance/callback#demo",
    ] {
        assert!(!eligible_route(base, &format!("{base}{path}")));
    }
    assert!(!eligible_route(
        base,
        "https://fixture.invalid/other/settings"
    ));
    assert!(eligible_route(base, &format!("{base}settings/profile")));
}

#[test]
fn source_keys_have_one_fixed_action_and_unbind_is_not_inheritance() {
    let keys = defaults();
    let bindings = Bindings::new(true, keys.clone());
    for (key, action) in keys.iter().zip(ACTIONS) {
        assert_eq!(bindings.resolve(key), Some(action));
    }
    let mut personal = keys.clone();
    personal[0].clear();
    personal[1] = "Alt+Shift+Q".into();
    let personal = Bindings::new(true, personal);
    assert_eq!(personal.resolve(""), None);
    assert_eq!(personal.resolve("Ctrl+S"), None);
    assert_eq!(personal.resolve("Alt+Shift+Q"), Some(Action::Search));
    assert_eq!(personal.resolve("Ctrl+W"), Some(Action::CloseTab));
    assert!(Bindings::new(false, keys).resolve("Ctrl+W").is_none());
}

#[test]
fn malformed_or_conflicting_native_input_fails_closed() {
    for invalid in [
        "Ctrl+C",
        "Alt+Shift+L",
        "Ctrl+K",
        "Ctrl+F",
        "ctrl+s",
        "Ctrl+Alt+Q",
        "Ctrl+S\n",
    ] {
        let mut keys = defaults();
        keys[0] = invalid.into();
        assert!(Bindings::new(true, keys).resolve("Ctrl+W").is_none());
    }
}

#[test]
fn accelerator_gate_excludes_altgr_ime_system_and_text_keys() {
    assert_eq!(
        physical(9, true, false, true, false).as_deref(),
        Some("Ctrl+Shift+Tab")
    );
    assert_eq!(
        physical(0x57, true, false, false, false).as_deref(),
        Some("Ctrl+W")
    );
    assert_eq!(
        physical(0x31, false, true, true, false).as_deref(),
        Some("Alt+Shift+1")
    );
    for (key, ctrl, alt, shift, win) in [
        (0x57, false, false, false, false),
        (0x57, true, true, false, false),
        (0xe5, true, false, false, false),
        (0x43, true, false, false, false),
        (0x57, true, false, false, true),
        (9, false, true, true, false),
        (0x7b, false, false, false, false),
        (0x53, false, true, true, false),
    ] {
        assert_eq!(physical(key, ctrl, alt, shift, win), None);
    }
}

#[test]
fn browser_zoom_gate_only_enables_zoom_not_other_browser_accelerators() {
    let zoom = [0xbb, 0x6b, 0xbd, 0x6d, 0x30, 0x60];
    for key in 0..=0xff {
        assert_eq!(
            browser_zoom_key(key, true, false, false, false),
            zoom.contains(&key),
            "unexpected Ctrl+{key:x} browser accelerator"
        );
    }
    for key in zoom {
        assert!(!browser_zoom_key(key, false, false, false, false));
        assert!(!browser_zoom_key(key, true, true, false, false));
        assert!(!browser_zoom_key(key, true, false, false, true));
        assert!(!browser_zoom_key(key, true, true, true, false));
        assert_eq!(
            browser_zoom_key(key, true, false, true, false),
            matches!(key, 0xbb | 0x6b)
        );
    }
}

#[test]
fn zoom_is_independent_of_shell_bindings_but_a_configured_reset_key_keeps_its_action() {
    for key in [0xbb, 0xbd, 0x6b, 0x6d] {
        assert!(browser_zoom_key(key, true, false, false, false));
        assert!(physical(key, true, false, false, false).is_none());
    }
    let chord = physical(0x30, true, false, false, false).unwrap();
    assert_eq!(chord, "Ctrl+0");
    assert!(Bindings::new(true, defaults()).resolve(&chord).is_none());
    let mut custom = defaults();
    custom[0] = chord.clone();
    assert_eq!(Bindings::new(true, custom).resolve(&chord), Some(Action::Save));
    assert!(Bindings::new(false, defaults()).resolve(&chord).is_none());
}

fn step(core: &ICoreWebView2, expr: &str) -> u8 {
    let answer = Rc::new(Cell::new(None));
    let out = answer.clone();
    execute(core, expr.to_owned(), move |n| out.set(Some(n))).unwrap();
    super::super::tests::pump_until(|| answer.get().is_some());
    answer.get().unwrap()
}

// Explicitly interactive: the batch goes only after the OS foreground window and the
// fixture's DOM focus have both been verified. No close key, external service or profile.
#[test]
#[ignore = "requires an unlocked interactive Windows desktop; briefly focuses an offline fixture"]
fn real_controller_routes_focused_keys_and_leaves_terminal_input_alone() {
    use super::super::tests::{
        StoragePage, exited, open, pump_until, ready as controller_ready, run_directory,
        test_window,
    };
    use windows::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{
                DestroyWindow, GetForegroundWindow, SW_SHOW, SetForegroundWindow, ShowWindow,
            },
        },
    };
    fn key(hwnd: HWND, core: &ICoreWebView2, vk: VIRTUAL_KEY) {
        assert_eq!(
            step(core, "document.hasFocus()?1:0"),
            1,
            "fixture top document must have focus"
        );
        let input = |v, up| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: v,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS::default()
                    },
                    ..Default::default()
                },
            },
        };
        let all = [
            input(VK_CONTROL, false),
            input(vk, false),
            input(vk, true),
            input(VK_CONTROL, true),
        ];
        unsafe {
            assert_eq!(
                GetForegroundWindow(),
                hwnd,
                "never send to a different foreground window"
            );
            for m in [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN] {
                assert!(GetAsyncKeyState(i32::from(m.0)) >= 0);
            }
            assert_eq!(SendInput(&all, size_of::<INPUT>() as i32), all.len() as u32);
        }
    }
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let root = run_directory();
    let udf = root.join("keys");
    std::fs::create_dir(&udf).unwrap();
    let hwnd = test_window();
    let (pane, events) = open(hwnd, &udf);
    let gate = Rc::new(Cell::new(true));
    let granted = gate.clone();
    pane.set_shortcut_guard(move || granted.get());
    pane.set_shortcuts(Bindings::new(true, defaults()));
    pane.set_bounds(0, 0, 640, 360).unwrap();
    controller_ready(&[(&pane, &events)]);
    let fixture = StoragePage::install(&pane);
    fixture.visit(&pane, "", "empty");
    let core = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
    assert_eq!(
        step(
            &core,
            "(()=>{history.replaceState({},'', '/test/settings');const main=document.createElement('main');main.innerHTML='<input id=field><div class=xterm><input id=terminal></div><div class=mantine-Affix-root><button class=mantine-Button-root>commit</button></div>';document.body.append(main);main.querySelector('button').onclick=()=>document.title='saved';main.querySelector('#terminal').onkeydown=e=>{if(e.ctrlKey&&e.key==='j'){document.title='terminal';e.preventDefault()}};return 1})()"
        ),
        1
    );
    pump_until(|| pane.0.shortcuts.installed.get() == Some(pane.0.doc.get()));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    pane.focus().unwrap();
    assert_eq!(
        step(
            &core,
            "(()=>{document.querySelector('#field').focus();return 1})()"
        ),
        1
    );
    key(hwnd, &core, VK_S);
    pump_until(|| {
        platform::string(|p| unsafe { core.DocumentTitle(p) }).is_ok_and(|s| s == "saved")
    });
    // Exercise the real native accelerator -> browser zoom -> SDK notification path,
    // not a direct Surface call or a renderer-only CDP key. Ctrl+0 is not bound here.
    let zoom_count = || {
        events
            .borrow()
            .iter()
            .filter(|e| matches!(e, NativeEvent::ZoomChanged(_)))
            .count()
    };
    let before_zoom = zoom_count();
    key(hwnd, &core, VK_ADD);
    pump_until(|| zoom_count() > before_zoom);
    let factor = events
        .borrow()
        .iter()
        .rev()
        .find_map(|e| match e {
            NativeEvent::ZoomChanged(factor) => Some(*factor),
            _ => None,
        })
        .unwrap();
    assert!(factor > 1.0);
    assert_eq!(step(&core, "document.activeElement.id==='field'?1:0"), 1);
    assert_eq!(unsafe { GetForegroundWindow() }, hwnd);
    let before_reset = zoom_count();
    key(hwnd, &core, VK_0);
    pump_until(|| zoom_count() > before_reset);
    assert!(
        events
            .borrow()
            .iter()
            .rev()
            .find_map(|e| match e {
                NativeEvent::ZoomChanged(factor) => Some((*factor - 1.0).abs() < 1e-6),
                _ => None,
            })
            .unwrap()
    );
    // An unsupported Save must stay with this same physical foreground document.
    let source = platform::string(|p| unsafe { core.Source(p) }).unwrap();
    let unavailable = events
        .borrow()
        .iter()
        .filter(|e| matches!(e, NativeEvent::Shortcut(Action::Unavailable)))
        .count();
    assert_eq!(
        step(
            &core,
            r#"(()=>{
                document.querySelector('.mantine-Affix-root button').remove();
                document.title='unsupported';
                document.querySelector('#field').focus();
                return 1;
            })()"#,
        ),
        1,
    );
    key(hwnd, &core, VK_S);
    pump_until(|| {
        events
            .borrow()
            .iter()
            .filter(|e| matches!(e, NativeEvent::Shortcut(Action::Unavailable)))
            .count() == unavailable + 1
    });
    assert_eq!(platform::string(|p| unsafe { core.Source(p) }).unwrap(), source);
    assert_eq!(
        step(
            &core,
            "document.title==='unsupported'&&document.activeElement.id==='field'?1:0",
        ),
        1,
    );
    assert_eq!(unsafe { GetForegroundWindow() }, hwnd);
    assert_eq!(
        step(
            &core,
            r#"(()=>{
                const button=document.createElement('button');
                button.className='mantine-Button-root';button.textContent='commit';
                button.onclick=()=>document.title='saved';
                document.querySelector('.mantine-Affix-root').append(button);
                return 1;
            })()"#,
        ),
        1,
    );
    assert_eq!(
        step(&core, "(()=>{document.activeElement.blur();return 1})()"),
        1
    );
    key(hwnd, &core, VK_TAB);
    pump_until(|| {
        events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::Shortcut(Action::NextTab)))
    });
    assert_eq!(
        step(
            &core,
            "(()=>{document.querySelector('#terminal').focus();return 1})()"
        ),
        1
    );
    key(hwnd, &core, VK_J);
    pump_until(|| {
        platform::string(|p| unsafe { core.DocumentTitle(p) }).is_ok_and(|s| s == "terminal")
    });
    assert_eq!(
        step(&core, "(()=>{document.activeElement.blur();return 1})()"),
        1
    );
    key(hwnd, &core, VK_J);
    pump_until(|| {
        events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::Shortcut(Action::Downloads)))
    });
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| matches!(e, NativeEvent::Shortcut(Action::Downloads)))
            .count(),
        1
    );
    gate.set(false);
    assert!(pane.page_shortcut(Action::Save).is_err());
    drop(core);
    drop(pane);
    pump_until(|| exited(&events));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    std::fs::remove_dir_all(root).unwrap();
}

// Separate from the physical foreground test above. Input.dispatchKeyEvent is scoped to
// this one hidden WebView2 document; it cannot type into the user's desktop. This proves
// the real renderer adapter/receipt path, NOT delivery of Win32 AcceleratorKeyPressed.
#[test]
#[ignore = "requires the Windows WebView2 runtime; no foreground window or physical input required"]
fn real_controller_targeted_input_checks_page_receipts_without_desktop_keys() {
    use super::super::tests::{
        StoragePage, exited, open, pump_until, ready as controller_ready, run_directory,
        test_window,
    };
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use windows::{
        Win32::{
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            UI::WindowsAndMessaging::DestroyWindow,
        },
        core::{PCWSTR, w},
    };
    fn cdp(core: &ICoreWebView2, method: PCWSTR, params: serde_json::Value) {
        let wide: Vec<_> = params.to_string().encode_utf16().chain(Some(0)).collect();
        let done = Rc::new(Cell::new(None));
        let completed = done.clone();
        unsafe {
            core.CallDevToolsProtocolMethod(
                method,
                PCWSTR(wide.as_ptr()),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, reply| {
                    completed.set(Some(hr.is_ok() && reply.trim() == "{}"));
                    Ok(())
                })),
            )
            .unwrap();
        }
        pump_until(|| done.get().is_some());
        assert_eq!(done.get(), Some(true));
    }
    fn ctrl(core: &ICoreWebView2, key: &str, code: &str, vk: u32) {
        for event in ["rawKeyDown", "keyUp"] {
            cdp(
                core,
                w!("Input.dispatchKeyEvent"),
                serde_json::json!({"type":event, "modifiers":2,
                "key":key,"code":code,"windowsVirtualKeyCode":vk,"nativeVirtualKeyCode":vk}),
            );
        }
    }
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let hwnd = test_window();
    let root = run_directory();
    let profile = root.join("targeted");
    std::fs::create_dir(&profile).unwrap();
    let (pane, events) = open(hwnd, &profile);
    pane.set_shortcut_guard(|| true);
    pane.set_shortcuts(Bindings::new(true, defaults()));
    pane.set_bounds(0, 0, 640, 360).unwrap();
    controller_ready(&[(&pane, &events)]);
    let fixture = StoragePage::install(&pane);
    fixture.visit(&pane, "", "empty");
    let core = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
    cdp(
        &core,
        w!("Emulation.setFocusEmulationEnabled"),
        serde_json::json!({"enabled":true}),
    );
    assert_eq!(
        step(
            &core,
            "(()=>{history.replaceState({},'', '/test/settings');const m=document.createElement('main');m.innerHTML='<input id=field><div class=xterm><input id=terminal></div><button id=save data-nf-shortcut=settings-save>Local fixture</button>';document.body.append(m);m.querySelector('#save').onclick=()=>document.title='saved';m.querySelector('#terminal').onkeydown=e=>{if(e.isTrusted&&e.ctrlKey&&e.key==='j'){document.title='terminal';e.preventDefault()}};m.querySelector('#field').focus();return document.hasFocus()?1:0})()"
        ),
        1
    );
    pump_until(|| pane.0.shortcuts.installed.get() == Some(pane.0.doc.get()));
    let receipt = |a| step(&core, &invoke(&pane.0.shortcuts, 0, a));
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 1);
    assert_eq!(receipt(Action::Save), 0);
    assert_eq!(
        step(
            &core,
            "document.title==='saved'&&document.activeElement.id==='field'?1:0"
        ),
        1
    );
    assert_eq!(
        step(
            &core,
            "(()=>{document.querySelector('#terminal').focus();return 1})()"
        ),
        1
    );
    ctrl(&core, "j", "KeyJ", 74);
    assert_eq!(receipt(Action::Downloads), 0);
    assert_eq!(step(&core, "document.title==='terminal'?1:0"), 1);
    // These are targeted renderer receipts, not Win32 input or Manager navigation tests.
    let check = |script: &str| assert_eq!(step(&core, script), 1);
    let source = platform::string(|p| unsafe { core.Source(p) }).unwrap();
    check(r#"(()=>{
        document.querySelector('#field').focus();document.querySelector('#save').remove();
        document.title='unchanged';return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 3);
    check("document.title==='unchanged'&&document.activeElement.id==='field'?1:0");
    // A control appearing after the key cannot become the target of that old receipt.
    ctrl(&core, "s", "KeyS", 83);
    check(r#"(()=>{
        const button=document.createElement('button');button.id='save';
        button.setAttribute('data-nf-shortcut','settings-save');button.textContent='Late';
        button.onclick=()=>document.title='late';document.querySelector('main').append(button);
        return 1;
    })()"#);
    assert_eq!(receipt(Action::Save), 2);
    check("document.title==='unchanged'?1:0");
    ctrl(&core, "s", "KeyS", 83);
    check(r#"(()=>{
        const old=document.querySelector('#save'), fresh=old.cloneNode(true);
        fresh.onclick=()=>document.title='replacement';old.replaceWith(fresh);return 1;
    })()"#);
    assert_eq!(receipt(Action::Save), 2);
    check("document.title==='unchanged'?1:0");
    check("(()=>{document.querySelector('#save').disabled=true;return 1})()");
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 3);
    check(r#"(()=>{
        const first=document.querySelector('#save');first.disabled=false;
        const other=first.cloneNode(true);other.id='duplicate';
        other.onclick=()=>document.title='duplicate';document.querySelector('main').append(other);
        return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 3);
    check("document.title==='unchanged'&&document.activeElement.id==='field'?1:0");
    // When the site's own handler consumes an unsupported Save, no unavailable action follows.
    check(r#"(()=>{
        document.querySelector('#save').remove();document.querySelector('#duplicate').remove();
        document.onkeydown=e=>{if(e.ctrlKey&&e.key==='s'){document.title='site-saved';e.preventDefault()}};
        return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 2);
    check("document.title==='site-saved'?1:0");
    check(r#"(()=>{
        document.onkeydown=null;document.title='unchanged';
        const password=document.createElement('input');password.id='password';password.type='password';
        document.querySelector('main').append(password);password.focus();return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 0);
    check(r#"(()=>{
        const editor=document.createElement('textarea');editor.id='editor';
        document.querySelector('main').append(editor);editor.focus();return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    assert_eq!(receipt(Action::Save), 0);
    check(r#"(()=>{
        const button=document.createElement('button');button.id='save';
        button.setAttribute('data-nf-shortcut','settings-save');button.textContent='Current';
        button.onclick=()=>document.title='unexpected';document.querySelector('main').append(button);
        document.querySelector('#field').focus();return 1;
    })()"#);
    ctrl(&core, "s", "KeyS", 83);
    check("(()=>{history.replaceState({},'',location.pathname+'#changed');return 1})()");
    assert_eq!(receipt(Action::Save), 2);
    check("document.title==='unchanged'?1:0");
    check("(()=>{history.replaceState({},'', '/test/settings');return 1})()");
    assert_eq!(platform::string(|p| unsafe { core.Source(p) }).unwrap(), source);
    assert_eq!(
        step(&core, "(()=>{document.activeElement.blur();return 1})()"),
        1
    );
    ctrl(&core, "Tab", "Tab", 9);
    assert_eq!(receipt(Action::NextTab), 1);
    // Test-only renderer input does not grant a foreground OS window or produce a host command.
    assert!(
        !events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::Shortcut(_)))
    );
    drop(core);
    drop(pane);
    pump_until(|| exited(&events));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    std::fs::remove_dir_all(root).unwrap();
}
