//! Only host-authored text and opaque, per-button handles cross the toast boundary.
//! In particular an inbox action ID is a view hint, never an approval capability.
use std::time::{Duration, Instant};

pub(crate) const MAX_ARGUMENT: usize = 65;
const DECISION_TTL: Duration = Duration::from_secs(300);

pub(crate) fn valid_action(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Activation {
    pub action: String,
    pub handle: Option<String>,
}
impl Activation {
    pub fn parse(value: &str) -> Option<Self> {
        let (id, handle) = match value.split_once(':') {
            Some((id, token)) if valid_action(token) && token != id => (id, Some(token.to_owned())),
            Some(_) => return None,
            None => (value, None),
        };
        valid_action(id).then(|| Self { action: id.to_owned(), handle })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Category {
    Done,
    Waiting,
    Permission,
    Question,
    Plan,
    Outline,
    Chat,
    Review,
}
impl Category {
    pub fn parse(kind: &str, detail: &str) -> Option<Self> {
        Some(match (kind, detail) {
            ("done", "done") => Self::Done,
            ("waiting", "waiting") => Self::Waiting,
            ("waiting", "permission") => Self::Permission,
            ("waiting", "question") => Self::Question,
            ("waiting", "plan") => Self::Plan,
            ("waiting", "outline") => Self::Outline,
            ("chat", "chat") => Self::Chat,
            ("review", "review") => Self::Review,
            _ => return None,
        })
    }
    pub fn setting(self) -> &'static str {
        match self {
            Self::Done => "notifyDone",
            Self::Chat => "notifyChat",
            Self::Review => "notifyReview",
            Self::Plan => "notifyPlan",
            Self::Outline => "notifyOutline",
            _ => "notifyWaiting",
        }
    }
    fn title(self, zh: bool) -> &'static str {
        let (cn, en) = match self {
            Self::Done => ("叙述者已完成任务", "Narrator finished"),
            Self::Waiting => ("叙述者正在等待回复", "Narrator is waiting for you"),
            Self::Permission => ("有一项权限请求", "Permission requested"),
            Self::Question => ("叙述者有个问题", "Narrator has a question"),
            Self::Plan => ("有待确认的计划", "Plan ready for review"),
            Self::Outline => ("有待确认的大纲", "Outline ready for review"),
            Self::Chat => ("收到新消息", "New chat message"),
            Self::Review => ("有待处理的审阅", "Review requested"),
        };
        if zh { cn } else { en }
    }
}

pub(crate) struct Buttons {
    label: String,
    approve: String,
    deny: String,
    issued: Instant,
}
impl Buttons {
    fn new(id: &str, label: &str, issued: Instant, mut nonce: impl FnMut() -> String) -> Option<Self> {
        let (tool, short) = label.split_once(" #")?;
        if !matches!(tool, "Read" | "Glob" | "Grep" | "Edit" | "Write" | "Bash" | "WebFetch" | "StructView" | "StructSed")
            || short != &id[..8]
        {
            return None;
        }
        let (approve, deny) = (nonce(), nonce());
        if !valid_action(&approve) || !valid_action(&deny) || approve == deny || approve == id || deny == id {
            return None;
        }
        Some(Self { label: label.to_owned(), approve, deny, issued })
    }
    pub fn fresh(&self, now: Instant) -> bool {
        now.checked_duration_since(self.issued).is_some_and(|age| age < DECISION_TTL)
    }
    // Consume both choices together. The verb is selected here, never parsed from COM or IPC.
    pub fn redeem(self, token: &str, now: Instant) -> Option<&'static str> {
        if !self.fresh(now) { return None; }
        if token == self.approve { Some("approve") }
        else if token == self.deny { Some("deny") }
        else { None }
    }
}

pub(crate) struct Card<'a> {
    pub action: &'a str,
    pub category: Category,
    pub buttons: Option<Buttons>,
    pub view: String,
    pub server_name: &'a str,
    zh: bool,
}
impl<'a> Card<'a> {
    pub fn new(action: &'a str, category: Category, zh: bool, view: String) -> Option<Self> {
        (valid_action(action) && valid_action(&view) && action != view)
            .then_some(Self { action, category, zh, view, server_name: "", buttons: None })
    }
    pub fn enable_buttons(&mut self, label: &str, issued: Instant, nonce: impl FnMut() -> String) {
        if self.category == Category::Permission {
            self.buttons = Buttons::new(self.action, label, issued, nonce)
                .filter(|b| b.approve != self.view && b.deny != self.view);
        }
    }
    pub fn xml(&self) -> String {
        let id = self.action;
        // Display aliases are local, but never let an alias inject XML, bidi controls,
        // or a URI. A missing/unsafe alias leaves the local category visible.
        let name = self.server_name.trim();
        let title = self.category.title(self.zh);
        let title = if !name.is_empty() && name.chars().count() <= 48
            && name.chars().all(|c| c.is_alphanumeric() || " -_.()".contains(c)) {
            format!("{title} · {name}")
        } else {
            title.to_owned()
        };
        let (body, actions) = match &self.buttons {
            Some(b) => {
                let (approve, deny) = if self.zh { ("同意", "拒绝") } else { ("Approve", "Deny") };
                (b.label.as_str(), format!(
                    r#"<actions><action content="{approve}" arguments="{id}:{}" activationType="foreground"/><action content="{deny}" arguments="{id}:{}" activationType="foreground"/></actions>"#,
                    b.approve, b.deny
                ))
            }
            None => (if self.zh { "点击查看详情。" } else { "Open to view details." }, String::new()),
        };
        format!(r#"<toast activationType="foreground" launch="{id}:{}"><visual><binding template="ToastGeneric"><text>{title}</text><text>{body}</text></binding></visual>{actions}<audio silent="true"/></toast>"#, self.view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "0123456789abcdefedcba98765432100";
    const YES: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const NO: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    fn card(category: Category, label: &str, at: Instant) -> Card<'static> {
        let mut c = Card::new(ID, category, true, "c".repeat(32)).unwrap();
        let mut tokens = [YES, NO].into_iter();
        c.enable_buttons(label, at, || tokens.next().unwrap().to_owned());
        c
    }
    #[test]
    fn valid_com_arguments_are_exact_and_cannot_specify_a_verb() {
        assert_eq!(Activation::parse(ID).unwrap().handle, None);
        let button = format!("{ID}:{YES}");
        assert_eq!(button.len(), MAX_ARGUMENT);
        assert_eq!(Activation::parse(&button).unwrap().handle.as_deref(), Some(YES));
        for bad in [format!("{ID}:approve"), format!("{ID}:{ID}"), format!("{button}:"),
            format!("{button} "), format!("https://{ID}"), ID.to_uppercase(), format!("approve:{ID}")] {
            assert!(Activation::parse(&bad).is_none());
        }
    }
    #[test]
    fn every_non_permission_pair_is_view_only_even_with_a_valid_label() {
        for (kind, detail, title) in [("done", "done", "已完成"), ("waiting", "waiting", "等待"),
            ("waiting", "question", "问题"), ("waiting", "plan", "计划"), ("waiting", "outline", "大纲"),
            ("chat", "chat", "消息"), ("review", "review", "审阅")] {
            let category = Category::parse(kind, detail).unwrap();
            assert!(category.setting().starts_with("notify"));
            let xml = card(category, "Read #01234567", Instant::now()).xml();
            assert!(xml.contains(title) && !xml.contains("<actions") && !xml.contains("Read #"));
            assert_eq!(xml.matches(r#"silent="true""#).count(), 1);
        }
        for bad in [("done", "permission"), ("waiting", "reflection"), ("error", "error"), ("waiting", "<test>")] {
            assert!(Category::parse(bad.0, bad.1).is_none());
        }
    }
    #[test]
    fn alias_text_never_changes_the_xml_or_the_action() {
        let mut c = card(Category::Permission, "Read #01234567", Instant::now());
        c.server_name = "工作站 1";
        assert!(c.xml().contains("工作站 1"));
        for alias in ["<action/>", "&lt;", "https://example.invalid", "hide\u{202e}text", "x\ny"] {
            c.server_name = alias;
            let xml = c.xml();
            assert!(!xml.contains(alias));
            assert_eq!(xml.matches("<action ").count(), 2);
        }
    }
    #[test]
    fn the_exact_label_and_two_unique_handles_are_required_and_expire_together() {
        let now = Instant::now();
        for label in ["", "Read #01234566", "Read #01234567 ", "Tool #01234567", "<action/> #01234567", "Read\n #01234567"] {
            let c = card(Category::Permission, label, now);
            assert!(c.buttons.is_none() && !c.xml().contains("<actions"));
        }
        let mut c = Card::new(ID, Category::Permission, false, "c".repeat(32)).unwrap();
        c.enable_buttons("Read #01234567", now, || YES.to_owned());
        assert!(c.buttons.is_none());
        let make = || card(Category::Permission, "Read #01234567", now);
        let xml = make().xml();
        assert!(xml.contains("Read #01234567") && xml.contains(&format!("{ID}:{YES}")) && xml.contains(&format!("{ID}:{NO}")));
        assert_eq!(xml.matches("<action ").count(), 2);
        let view = "c".repeat(32);
        assert!(xml.contains(&format!(r#"launch="{ID}:{view}""#)));
        assert!(Card::new(ID, Category::Permission, true, ID.into()).is_none());
        let mut c = Card::new(ID, Category::Permission, true, YES.into()).unwrap();
        let mut clash = [YES, NO].into_iter();
        c.enable_buttons("Read #01234567", now, || clash.next().unwrap().to_owned());
        assert!(c.buttons.is_none());
        assert_eq!(make().buttons.unwrap().redeem(YES, now), Some("approve"));
        assert_eq!(make().buttons.unwrap().redeem(NO, now), Some("deny"));
        assert_eq!(make().buttons.unwrap().redeem(ID, now), None);
        assert_eq!(make().buttons.unwrap().redeem(YES, now + DECISION_TTL), None);
    }
}
