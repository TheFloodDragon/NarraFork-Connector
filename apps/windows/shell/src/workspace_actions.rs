//! Native confirmation and a narrow projection of an already-authorized layout.
use crate::{
    app::{Reply, Server},
    partition::valid_id,
    workspace::Slot,
};
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW},
};

pub fn confirm(hwnd: HWND, action: &str, srv: Option<&Server>) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let verb = match action {
        "logout" => {
            "Sign out, close all panes and delete the saved login and local site data for this server?"
        }
        "remove" => "Remove this server, close all its panes and delete its login and site data?",
        "disconnect" => "Disconnect and close this server's open panes? Site data will be kept.",
        "exit" => "Exit Connector and close the open panes? Unsaved changes may be lost.",
        "close" => "Close the selected panes? Unsaved changes may be lost.",
        _ => return false,
    };
    let text = match srv {
        Some(s) => format!("{verb}\n\n{}", s.url),
        None => verb.to_owned(),
    };
    let message: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
    let title: Vec<_> = "NarraFork Connector\0".encode_utf16().collect();
    unsafe {
        MessageBoxW(
            hwnd,
            message.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

pub struct Placement {
    pub server: String,
    pub slot: Slot,
    pub detached: bool,
    pub main_tab: bool,
    pub key: u64,
}
pub struct Restore {
    pub slots: Vec<Placement>,
    pub ratio: u32,
    pub focus: Option<u64>,
    pub active_tab: Option<u64>,
}
// Reserved manager window/group IDs, outside the legacy split/detached range.
const MANAGER_GROUP: u64 = 1_000_000;
impl Restore {
    pub fn parse(snapshot: &Value, revision: u64) -> Result<Self, String> {
        if snapshot["revision"].as_u64() != Some(revision) {
            return Err("layout_revision_conflict".into());
        }
        if snapshot["withheld"] != false {
            return Err("layout_withheld".into());
        }
        let layout = &snapshot["layout"];
        if layout["version"] != 1 {
            return Err("unsupported_layout_version".into());
        }
        let windows = layout["windows"].as_array().ok_or("invalid_layout")?;
        let mut result = Self {
            slots: vec![],
            ratio: 50,
            focus: layout["focusedPane"].as_u64(),
            active_tab: None,
        };
        fn group(
            r: &mut Restore,
            g: &Value,
            slot: Slot,
            detached: bool,
            main: bool,
        ) -> Result<(), String> {
            if g["type"] != "group" {
                return Err("unsupportedLayoutShape".into());
            }
            let tabs = g["tabs"].as_array().ok_or("invalid_layout")?;
            if tabs.is_empty() || (!main && tabs.len() != 1) {
                return Err("unsupportedLayoutShape".into());
            }
            if r.slots.len().saturating_add(tabs.len()) > 6 {
                return Err("paneLimit".into());
            }
            for t in tabs {
                let id = t["serverId"]
                    .as_str()
                    .filter(|s| valid_id(s))
                    .ok_or("invalid_layout")?;
                let key = t["id"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("invalid_layout")?;
                if t["route"] != "/" || r.slots.iter().any(|p| p.key == key) {
                    return Err("unsupportedLayoutRoute".into());
                }
                r.slots.push(Placement {
                    server: id.into(),
                    slot,
                    detached,
                    main_tab: main,
                    key,
                });
            }
            if main {
                let active = g["active"]
                    .as_u64()
                    .filter(|k| tabs.iter().any(|t| t["id"].as_u64() == Some(*k)))
                    .ok_or("invalid_layout")?;
                r.active_tab = Some(active);
            }
            Ok(())
        }
        let mut last = 0;
        for w in windows {
            let root = &w["root"];
            let id = w["id"]
                .as_u64()
                .filter(|id| *id > last)
                .ok_or("unsupportedLayoutShape")?;
            last = id;
            if id == MANAGER_GROUP {
                if root["id"].as_u64() != Some(MANAGER_GROUP) {
                    return Err("unsupportedLayoutShape".into());
                }
                group(&mut result, root, Slot::Left, false, true)?;
            } else if id == 1 && root["type"] == "split" {
                if root["axis"] != "horizontal" {
                    return Err("unsupportedLayoutShape".into());
                }
                let bp = root["ratioBp"]
                    .as_u64()
                    .filter(|n| (2000..=8000).contains(n) && n % 100 == 0)
                    .ok_or("unsupportedLayoutShape")?;
                if root["id"] != 3 || root["first"]["id"] != 1 || root["second"]["id"] != 2 {
                    return Err("unsupportedLayoutShape".into());
                }
                result.ratio = (bp / 100) as u32;
                group(&mut result, &root["first"], Slot::Left, false, false)?;
                group(&mut result, &root["second"], Slot::Right, false, false)?;
            } else {
                let offset = if id == 1 {
                    0
                } else {
                    id.checked_mul(2).ok_or("unsupportedLayoutShape")?
                };
                let key = root["id"].as_u64().ok_or("unsupportedLayoutShape")?;
                let slot = match key.checked_sub(offset) {
                    Some(1) => Slot::Left,
                    Some(2) => Slot::Right,
                    _ => return Err("unsupportedLayoutShape".into()),
                };
                group(&mut result, root, slot, id != 1, false)?;
            }
        }
        if result.slots.len() > 6 {
            return Err("paneLimit".into());
        }
        Ok(result)
    }
}
pub fn view_challenge(data: Value) -> Reply {
    let mut out = json!({});
    for k in ["status", "actionId", "serverId", "authEpoch", "kind"] {
        if let Some(v) = data.get(k) {
            out[k] = v.clone()
        }
    }
    // The native host may later revalidate the pending object; JS gets no capability or path.
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_projection_never_accepts_private_url_or_withheld() {
        let mut s = json!({"revision":3,"withheld":false,"layout":{"version":1,"windows":[{"id":1,"root":{"type":"group","id":2,"tabs":[{"id":1,"serverId":"a".repeat(32),"route":"/"}]}}]}});
        assert_eq!(Restore::parse(&s, 3).unwrap().slots[0].slot, Slot::Right);
        assert!(Restore::parse(&s, 2).is_err());
        s["withheld"] = json!(true);
        assert!(Restore::parse(&s, 3).is_err());
        s["withheld"] = json!(false);
        s["layout"]["windows"][0]["root"]["tabs"][0]["route"] = json!("/private?q=1");
        assert!(Restore::parse(&s, 3).is_err())
    }
    #[test]
    fn no_native_challenge_goes_to_ui() {
        let v = view_challenge(
            json!({"status":"revalidate","challengeId":"local","businessId":"hidden"}),
        )
        .unwrap();
        assert_eq!(v, json!({"status":"revalidate"}))
    }

    #[test]
    fn manager_tabs_have_their_own_group_alongside_legacy_windows() {
        let tab = |id: u64| json!({"id":id,"serverId":"a".repeat(32),"route":"/"});
        let group = |id: u64, active: u64, tabs: Vec<Value>| json!({"type":"group","id":id,"active":active,"tabs":tabs});
        let snap = |w: Value| json!({"revision":1,"withheld":false,"layout":{"version":1,"windows":w,"focusedPane":4}});
        let old = json!({"id":1,"root":{"type":"split","id":3,"axis":"horizontal","ratioBp":3700,"first":group(1,1,vec![tab(1)]),"second":group(2,2,vec![tab(2)])}});
        let detached = json!({"id":2,"root":group(5,3,vec![tab(3)])});
        let manager = json!({"id":MANAGER_GROUP,"root":group(MANAGER_GROUP,4,vec![tab(4),tab(5)])});
        let r = Restore::parse(&snap(json!([old, detached, manager])), 1).unwrap();
        assert_eq!(r.ratio, 37);
        assert_eq!(r.active_tab, Some(4));
        assert_eq!(
            r.slots
                .iter()
                .map(|p| (p.main_tab, p.detached))
                .collect::<Vec<_>>(),
            [
                (false, false),
                (false, false),
                (false, true),
                (true, false),
                (true, false)
            ]
        );
        for invalid in [
            group(2, 4, vec![tab(4), tab(5)]),
            group(MANAGER_GROUP, 6, vec![tab(4), tab(5)]),
            group(MANAGER_GROUP, 4, vec![tab(4), tab(4)]),
        ] {
            assert!(
                Restore::parse(&snap(json!([{"id":MANAGER_GROUP,"root":invalid}])), 1).is_err()
            );
        }
        assert!(
            Restore::parse(
                &snap(json!([{"id":1,"root":group(1,4,vec![tab(4),tab(5)])}])),
                1
            )
            .is_err()
        );
    }
}
