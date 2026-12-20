//! Native-only toast projections and one-use grants. No quick action or grant reaches WebView IPC.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const MAX_GRANTS: usize = 2048;

pub(crate) fn valid_action(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Activation {
    View(String),
    Card { notice: String, nonce: String },
    Decide { notice: String, nonce: String },
}
impl Activation {
    // These are the only two wire forms accepted by the native COM callback.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        if valid_action(value) {
            return Some(Self::View(value.into()));
        }
        let conditional = value.strip_prefix("decide:");
        let (notice, nonce) = conditional.unwrap_or(value).split_once(':')?;
        if !valid_action(notice) || !valid_action(nonce) || notice == nonce {
            return None;
        }
        Some(if conditional.is_some() {
            Self::Decide {
                notice: notice.into(),
                nonce: nonce.into(),
            }
        } else {
            Self::Card {
                notice: notice.into(),
                nonce: nonce.into(),
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Detail {
    Outline,
    Plan,
    Other,
}
impl Detail {
    pub(super) fn from_row(row: &Value) -> Self {
        match row["detail"].as_str() {
            Some("outline") => Self::Outline,
            Some("plan") => Self::Plan,
            _ => Self::Other,
        }
    }
    fn text(self) -> &'static str {
        match self {
            Self::Outline => "大纲变更待查看",
            Self::Plan => "计划待查看",
            Self::Other => "打开收件箱查看提醒",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickVerb {
    ConfirmOutline,
    ApprovePlan,
    ExecuteDraft,
}
impl QuickVerb {
    fn parse(value: &str, detail: Detail) -> Option<Self> {
        match (value, detail) {
            ("confirmOutline", Detail::Outline) => Some(Self::ConfirmOutline),
            ("approvePlan", Detail::Plan) => Some(Self::ApprovePlan),
            ("executeDraft", Detail::Plan) => Some(Self::ExecuteDraft),
            _ => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::ConfirmOutline => "同意变更",
            Self::ApprovePlan => "同意计划",
            Self::ExecuteDraft => "按草稿执行",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Quick {
    pub action: String,
    verb: QuickVerb,
    summary: String,
}
impl Quick {
    pub(super) fn from_row(row: &Value) -> Option<Self> {
        // Chat, group/privacy/test notices and unknown kinds can never carry an approval.
        if row["kind"] != "waiting" {
            return None;
        }
        let quick = row.get("quick")?.as_object()?;
        let action = quick
            .get("actionId")?
            .as_str()
            .filter(|s| valid_action(s))?;
        let verb = QuickVerb::parse(quick.get("verb")?.as_str()?, Detail::from_row(row))?;
        let summary = quick.get("summary")?.as_str()?;
        // Never truncate what the user is asked to approve. Invalid/oversized summaries become
        // view-only notifications, rather than an action whose meaning is hidden by truncation.
        if summary.trim() != summary
            || summary.is_empty()
            || summary.len() > 640
            || summary.chars().count() > 160
            || summary.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
            })
        {
            return None;
        }
        Some(Self {
            action: action.into(),
            verb,
            summary: summary.into(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecisionStatus {
    Success,
    Changed,
    Denied,
    Gone,
    Unknown,
    Unavailable,
}
impl DecisionStatus {
    pub(super) fn from_reply(value: &Value) -> Self {
        match value["status"].as_str() {
            Some("success") => Self::Success,
            Some("changed") => Self::Changed,
            Some("denied") => Self::Denied,
            Some("gone") => Self::Gone,
            Some("unavailable") => Self::Unavailable,
            _ => Self::Unknown,
        }
    }
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Changed => "changed",
            Self::Denied => "denied",
            Self::Gone => "gone",
            Self::Unknown => "unknown",
            Self::Unavailable => "unavailable",
        }
    }
    fn text(self) -> &'static str {
        match self {
            Self::Success => "已同意。执行进度请在应用内查看。",
            Self::Changed => "内容已变化，请重新查看后决定。",
            Self::Denied => "当前无权处理，请在应用内查看。",
            Self::Gone => "此待办已处理或已撤销。",
            Self::Unknown => "结果尚不确定，请在收件箱核对；不会自动重试。",
            Self::Unavailable => "当前无法处理，请在收件箱查看；不会自动重试。",
        }
    }
}

pub(crate) struct ToastContent {
    text: String,
    button: Option<(QuickVerb, String)>,
    pub(crate) quiet: bool,
}
impl Default for ToastContent {
    fn default() -> Self {
        Self::notification(Detail::Other, None)
    }
}
impl ToastContent {
    pub(super) fn notification(detail: Detail, quick: Option<(&Quick, &str)>) -> Self {
        match quick.filter(|(_, nonce)| valid_action(nonce)) {
            Some((quick, nonce)) => Self {
                text: format!("{} · {}", detail.text(), quick.summary),
                button: Some((quick.verb, nonce.into())),
                quiet: false,
            },
            None => Self {
                text: detail.text().into(),
                button: None,
                quiet: false,
            },
        }
    }
    pub(super) fn checking() -> Self {
        Self::feedback("正在核对…")
    }
    pub(super) fn submitting() -> Self {
        Self::feedback("正在提交…")
    }
    pub(super) fn result(status: DecisionStatus) -> Self {
        Self::feedback(status.text())
    }
    fn feedback(text: &str) -> Self {
        Self {
            text: text.into(),
            button: None,
            quiet: true,
        }
    }
    pub(crate) fn xml(&self, notice: &str) -> Option<String> {
        if !valid_action(notice) {
            return None;
        }
        let action = match &self.button {
            Some((verb, nonce)) if valid_action(nonce) => format!(
                r#"<actions><action content="{}" arguments="decide:{notice}:{nonce}" activationType="foreground"/></actions>"#,
                verb.label()
            ),
            _ => String::new(),
        };
        let text = self
            .text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
        Some(format!(
            r#"<toast activationType="foreground" launch="{notice}"><visual><binding template="ToastGeneric"><text>NarraFork Connector</text><text>{text}</text></binding></visual>{action}<audio silent="true"/></toast>"#
        ))
    }
}

#[derive(Clone)]
pub(super) struct Grant<O> {
    pub owner: O,
    pub lifecycle: u64,
    pub notice: String,
    pub quick: Quick,
}

pub(super) struct Grants<O> {
    live: BTreeMap<String, Grant<O>>,
    // Retain consumed IDs for the lifetime of this binding. Even if the outbox repeats an
    // uncertain request, this process never reissues a button for it or retries it.
    spent: BTreeSet<(O, String)>,
}
impl<O> Default for Grants<O> {
    fn default() -> Self {
        Self {
            live: BTreeMap::new(),
            spent: BTreeSet::new(),
        }
    }
}
impl<O: Clone + Ord> Grants<O> {
    pub(super) fn insert(&mut self, nonce: String, grant: Grant<O>) -> bool {
        if !valid_action(&nonce)
            || !valid_action(&grant.notice)
            || self.live.len() + self.spent.len() >= MAX_GRANTS
            || self.live.contains_key(&nonce)
            || self
                .spent
                .contains(&(grant.owner.clone(), grant.quick.action.clone()))
            || self
                .live
                .values()
                .any(|g| g.owner == grant.owner && g.quick.action == grant.quick.action)
        {
            return false;
        }
        self.live.insert(nonce, grant);
        true
    }
    pub(super) fn claim(&mut self, nonce: &str, notice: &str) -> Option<Grant<O>> {
        if self.live.get(nonce)?.notice != notice {
            return None;
        }
        let grant = self.live.remove(nonce)?;
        self.spent
            .insert((grant.owner.clone(), grant.quick.action.clone()));
        Some(grant)
    }
    pub(super) fn remove(&mut self, nonce: &str) {
        self.live.remove(nonce);
    }
    pub(super) fn withdraw(&mut self, owner: &O, ids: &BTreeSet<&str>) {
        self.live.retain(|_, g| {
            &g.owner != owner
                || !(ids.contains(g.notice.as_str()) || ids.contains(g.quick.action.as_str()))
        });
    }
    pub(super) fn reconcile(&mut self, lifecycle: u64, current: impl Fn(&O) -> bool) {
        self.live
            .retain(|_, g| g.lifecycle == lifecycle && current(&g.owner));
        self.spent.retain(|(o, _)| current(o));
    }
    pub(super) fn clear(&mut self) {
        self.live.clear();
        self.spent.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(c: char) -> String {
        c.to_string().repeat(32)
    }
    fn row() -> Value {
        json!({"kind":"waiting","detail":"outline","quick":{
            "actionId":id('a'),"verb":"confirmOutline","summary":"调整 2 步"}})
    }
    fn grant(owner: u8, notice: char) -> Grant<u8> {
        Grant {
            owner,
            lifecycle: 1,
            notice: id(notice),
            quick: Quick::from_row(&row()).unwrap(),
        }
    }

    #[test]
    fn view_and_decide_wire_forms_are_disjoint_and_bounded() {
        let (notice, nonce) = (id('b'), id('c'));
        assert_eq!(
            Activation::parse(&notice),
            Some(Activation::View(notice.clone()))
        );
        assert_eq!(
            Activation::parse(&format!("decide:{notice}:{nonce}")),
            Some(Activation::Decide {
                notice: notice.clone(),
                nonce: nonce.clone()
            })
        );
        for bad in [
            format!("decide:{notice}"),
            format!("decide:{notice}:{nonce}:extra"),
            format!("view:{notice}"),
            format!("decide:{notice}:{}", nonce.to_uppercase()),
            format!("https://example.invalid/{notice}"),
            format!("{notice}\0"),
        ] {
            assert!(Activation::parse(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_matching_explicit_quick_capabilities_get_fixed_buttons() {
        for (detail, verb, label) in [
            ("outline", "confirmOutline", "同意变更"),
            ("plan", "approvePlan", "同意计划"),
            ("plan", "executeDraft", "按草稿执行"),
        ] {
            let mut v = row();
            v["detail"] = json!(detail);
            v["quick"]["verb"] = json!(verb);
            let q = Quick::from_row(&v).unwrap();
            let xml = ToastContent::notification(Detail::from_row(&v), Some((&q, &id('c'))))
                .xml(&id('b'))
                .unwrap();
            assert!(xml.contains(label));
            assert!(xml.contains(&format!("launch=\"{}\"", id('b'))));
            assert!(xml.contains(&format!("arguments=\"decide:{}:{}\"", id('b'), id('c'))));
            assert!(!xml.contains(&id('a'))); // Core's write capability is never sent to Windows.
            assert!(!xml.contains("protocol") && !xml.contains("保存草稿"));
        }
        for (detail, verb) in [
            ("other", "confirmOutline"),
            ("plan", "confirmOutline"),
            ("outline", "approvePlan"),
            ("plan", "lockAndExecute"),
            ("plan", "POST"),
        ] {
            let mut v = row();
            v["detail"] = json!(detail);
            v["quick"]["verb"] = json!(verb);
            assert!(Quick::from_row(&v).is_none());
        }
        for kind in ["chat", "test", "group", "privacy", ""] {
            let mut v = row();
            v["kind"] = json!(kind);
            assert!(Quick::from_row(&v).is_none());
        }
        for detail in [Detail::Outline, Detail::Plan, Detail::Other] {
            let xml = ToastContent::notification(detail, None)
                .xml(&id('b'))
                .unwrap();
            assert!(!xml.contains("<actions") && !xml.contains("decide:"));
        }
    }

    #[test]
    fn summaries_are_minimal_and_xml_is_escaped_not_interpreted() {
        for summary in [
            "".into(),
            " ".into(),
            " private ".into(),
            "a\nb".into(),
            "a\u{202e}b".into(),
            "a\0b".into(),
            "x".repeat(161),
        ] {
            let mut v = row();
            v["quick"]["summary"] = json!(summary);
            assert!(Quick::from_row(&v).is_none());
        }
        let mut v = row();
        v["quick"]["summary"] = json!("<action arguments='x'/> & \"text\"");
        let q = Quick::from_row(&v).unwrap();
        let xml = ToastContent::notification(Detail::Outline, Some((&q, &id('c'))))
            .xml(&id('b'))
            .unwrap();
        assert!(xml.contains("&lt;action arguments=&apos;x&apos;/&gt; &amp; &quot;text&quot;"));
        assert_eq!(xml.matches("<action ").count(), 1);
        for field in ["actionId", "verb", "summary"] {
            let mut v = row();
            v["quick"].as_object_mut().unwrap().remove(field);
            assert!(Quick::from_row(&v).is_none());
        }
        assert!(Quick::from_row(&json!({"kind":"waiting","detail":"outline"})).is_none());
    }

    #[test]
    fn all_results_remove_buttons_are_silent_and_never_imply_execution_finished() {
        for code in [
            "success",
            "changed",
            "denied",
            "gone",
            "unknown",
            "unavailable",
        ] {
            let status = DecisionStatus::from_reply(&json!({"status":code}));
            assert_eq!(status.code(), code);
            let p = ToastContent::result(status);
            assert!(p.quiet);
            let xml = p.xml(&id('b')).unwrap();
            assert!(!xml.contains("<actions") && xml.contains("silent=\"true\""));
        }
        assert_eq!(
            DecisionStatus::from_reply(&json!({"status":"anything"})),
            DecisionStatus::Unknown
        );
        assert_eq!(
            DecisionStatus::from_reply(&json!({})),
            DecisionStatus::Unknown
        );
        assert!(
            ToastContent::result(DecisionStatus::Success)
                .text
                .contains("执行进度")
        );
    }

    #[test]
    fn grants_require_exact_binding_are_single_use_and_cannot_be_reissued() {
        let mut g = Grants::default();
        assert!(g.insert(id('c'), grant(1, 'b')));
        assert!(g.claim(&id('c'), &id('d')).is_none());
        assert!(g.claim(&id('d'), &id('b')).is_none());
        assert!(!g.insert(id('d'), grant(1, 'b')));
        assert_eq!(g.claim(&id('c'), &id('b')).unwrap().owner, 1);
        assert!(g.claim(&id('c'), &id('b')).is_none());
        assert!(!g.insert(id('d'), grant(1, 'b')));
        assert!(g.insert(id('d'), grant(2, 'b')));
    }

    #[test]
    fn grants_are_bounded_without_eviction_or_automatic_retry() {
        let mut g = Grants::default();
        for i in 0..MAX_GRANTS {
            let nonce = format!("{i:032x}");
            let mut issued = grant(1, 'b');
            issued.quick.action = format!("{:032x}", i + MAX_GRANTS);
            assert!(g.insert(nonce.clone(), issued));
            assert!(g.claim(&nonce, &id('b')).is_some());
        }
        assert!(!g.insert(id('c'), grant(2, 'b')));
        assert!(g.live.is_empty());
        assert_eq!(g.spent.len(), MAX_GRANTS);
        g.reconcile(1, |owner| *owner == 2);
        assert!(g.insert(id('c'), grant(2, 'b')));
        g.remove(&id('c'));
        assert!(g.claim(&id('c'), &id('b')).is_none());
    }
    #[test]
    fn invalid_quick_identifiers_and_progress_never_offer_a_button() {
        for bad in [
            id('a').to_uppercase(),
            "http://example.invalid".into(),
            "a".repeat(31),
            "f".repeat(33),
            "g".repeat(32),
        ] {
            let mut v = row();
            v["quick"]["actionId"] = json!(bad);
            assert!(Quick::from_row(&v).is_none());
        }
        for p in [ToastContent::checking(), ToastContent::submitting()] {
            assert!(p.quiet);
            assert!(!p.xml(&id('b')).unwrap().contains("<actions"));
        }
    }
    #[test]
    fn withdraw_by_view_or_quick_id_and_binding_changes_revoke_grants() {
        for withdrawn in ['a', 'b'] {
            let mut g = Grants::default();
            assert!(g.insert(id('c'), grant(1, 'b')));
            assert!(g.insert(id('d'), grant(2, 'b')));
            let removed = id(withdrawn);
            g.withdraw(&1, &[removed.as_str()].into_iter().collect());
            assert!(g.claim(&id('c'), &id('b')).is_none());
            assert!(g.claim(&id('d'), &id('b')).is_some());
        }
        let mut g = Grants::default();
        g.insert(id('c'), grant(1, 'b'));
        g.reconcile(2, |_| true);
        assert!(g.claim(&id('c'), &id('b')).is_none());
        g.insert(id('c'), grant(1, 'b'));
        g.reconcile(1, |_| false);
        assert!(g.claim(&id('c'), &id('b')).is_none());
        g.insert(id('c'), grant(1, 'b'));
        g.clear();
        assert!(g.claim(&id('c'), &id('b')).is_none());
    }
}
