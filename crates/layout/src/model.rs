use crate::{LayoutError, Result, SavedGeometry, MAX_SAFE_INTEGER};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const LAYOUT_VERSION: u16 = 1;
pub const MAX_WINDOWS: usize = 16;
pub const MAX_PANES: usize = 64;
pub const MAX_TREE_DEPTH: usize = 8;
pub const MIN_RATIO_BP: u16 = 1000;
pub const MAX_RATIO_BP: u16 = 9000;

pub fn is_server_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Exact canonical mount-relative paths. Any new static entry needs a route audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafeRoute {
    #[serde(rename = "/")]
    Home,
    #[serde(rename = "/search")]
    Search,
    #[serde(rename = "/messages")]
    Messages,
    #[serde(rename = "/learn")]
    Learn,
    #[serde(rename = "/changelog")]
    Changelog,
    #[serde(rename = "/licenses")]
    Licenses,
}

impl SafeRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "/",
            Self::Search => "/search",
            Self::Messages => "/messages",
            Self::Learn => "/learn",
            Self::Changelog => "/changelog",
            Self::Licenses => "/licenses",
        }
    }
    pub fn parse(path: &str) -> Result<Self> {
        match path {
            "/" => Ok(Self::Home),
            "/search" => Ok(Self::Search),
            "/messages" => Ok(Self::Messages),
            "/learn" => Ok(Self::Learn),
            "/changelog" => Ok(Self::Changelog),
            "/licenses" => Ok(Self::Licenses),
            _ => Err(LayoutError::Invalid("not a restorable static path")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScrollAnchor {
    /// Page-local numeric row hint, not a remote object or permission identifier.
    pub row: u64,
    pub offset_dip: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FocusTarget {
    Content,
    Composer,
    Navigation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pane {
    pub id: u32,
    pub server_id: String,
    pub route: SafeRoute,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<ScrollAnchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusTarget>,
}

impl Pane {
    pub fn home(id: u32, server_id: impl Into<String>) -> Self {
        Self {
            id,
            server_id: server_id.into(),
            route: SafeRoute::Home,
            anchor: None,
            focus: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Node {
    Group {
        id: u32,
        active: u32,
        tabs: Vec<Pane>,
    },
    Split {
        id: u32,
        axis: Axis,
        ratio_bp: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

impl Node {
    pub fn group(id: u32, pane: Pane) -> Self {
        Self::Group {
            id,
            active: pane.id,
            tabs: vec![pane],
        }
    }
    pub fn id(&self) -> u32 {
        match self {
            Self::Group { id, .. } | Self::Split { id, .. } => *id,
        }
    }
    pub(crate) fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Pane)) {
        match self {
            Self::Group { tabs, .. } => tabs.iter().for_each(f),
            Self::Split { first, second, .. } => {
                first.visit(f);
                second.visit(f);
            }
        }
    }
    pub(crate) fn is_active(&self, pane: u32) -> bool {
        match self {
            Self::Group { active, .. } => *active == pane,
            Self::Split { first, second, .. } => first.is_active(pane) || second.is_active(pane),
        }
    }
    pub(crate) fn first_active(&self) -> u32 {
        match self {
            Self::Group { active, .. } => *active,
            Self::Split { first, .. } => first.first_active(),
        }
    }
    fn filtered(&self, keep: &impl Fn(&Pane) -> bool) -> Option<Self> {
        match self {
            Self::Group { id, active, tabs } => {
                let kept: Vec<_> = tabs.iter().filter(|p| keep(p)).cloned().collect();
                let first = kept.first()?.id;
                Some(Self::Group {
                    id: *id,
                    active: if kept.iter().any(|p| p.id == *active) {
                        *active
                    } else {
                        first
                    },
                    tabs: kept,
                })
            }
            Self::Split {
                id,
                axis,
                ratio_bp,
                first,
                second,
            } => match (first.filtered(keep), second.filtered(keep)) {
                (Some(a), Some(b)) => Some(Self::Split {
                    id: *id,
                    axis: *axis,
                    ratio_bp: *ratio_bp,
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (a, b) => a.or(b),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayoutWindow {
    pub id: u32,
    pub root: Node,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<SavedGeometry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    pub version: u16,
    pub windows: Vec<LayoutWindow>,
    #[serde(default)]
    pub focused_pane: Option<u32>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            version: LAYOUT_VERSION,
            windows: vec![],
            focused_pane: None,
        }
    }
}

impl Layout {
    pub fn validate(&self) -> Result<()> {
        if self.version != LAYOUT_VERSION {
            return Err(LayoutError::UnsupportedVersion);
        }
        if self.windows.len() > MAX_WINDOWS {
            return Err(LayoutError::TooLarge);
        }
        let (mut windows, mut nodes, mut panes) =
            (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        fn walk(
            n: &Node,
            depth: usize,
            nodes: &mut BTreeSet<u32>,
            panes: &mut BTreeSet<u32>,
        ) -> Result<()> {
            if depth > MAX_TREE_DEPTH || nodes.len() >= 2 * MAX_PANES - 1 {
                return Err(LayoutError::TooLarge);
            }
            if n.id() == 0 || !nodes.insert(n.id()) {
                return Err(LayoutError::Invalid("invalid node ID"));
            }
            match n {
                Node::Split {
                    ratio_bp,
                    first,
                    second,
                    ..
                } => {
                    if !(MIN_RATIO_BP..=MAX_RATIO_BP).contains(ratio_bp) {
                        return Err(LayoutError::Invalid("split ratio out of bounds"));
                    }
                    walk(first, depth + 1, nodes, panes)?;
                    walk(second, depth + 1, nodes, panes)
                }
                Node::Group { active, tabs, .. } => {
                    if tabs.is_empty() || !tabs.iter().any(|p| p.id == *active) {
                        return Err(LayoutError::Invalid("invalid active tab"));
                    }
                    if panes.len().saturating_add(tabs.len()) > MAX_PANES {
                        return Err(LayoutError::TooLarge);
                    }
                    for p in tabs {
                        if p.id == 0 || !panes.insert(p.id) || !is_server_id(&p.server_id) {
                            return Err(LayoutError::Invalid("invalid pane identity"));
                        }
                        if p.anchor.is_some_and(|a| {
                            a.row > MAX_SAFE_INTEGER || a.offset_dip.unsigned_abs() > 32768
                        }) {
                            return Err(LayoutError::Invalid("anchor out of bounds"));
                        }
                    }
                    Ok(())
                }
            }
        }
        for w in &self.windows {
            if w.id == 0 || !windows.insert(w.id) {
                return Err(LayoutError::Invalid("invalid window ID"));
            }
            if let Some(g) = w.geometry {
                g.validate()?;
            }
            walk(&w.root, 1, &mut nodes, &mut panes)?;
        }
        if self
            .focused_pane
            .is_some_and(|p| !self.windows.iter().any(|w| w.root.is_active(p)))
        {
            return Err(LayoutError::Invalid("focus must be an active tab"));
        }
        Ok(())
    }

    pub fn panes(&self) -> Vec<&Pane> {
        let mut panes = Vec::new();
        for w in &self.windows {
            w.root.visit(&mut |p| panes.push(p));
        }
        panes
    }

    pub(crate) fn filtered(&self, keep: impl Fn(&Pane) -> bool) -> Self {
        let windows: Vec<_> = self
            .windows
            .iter()
            .filter_map(|w| {
                Some(LayoutWindow {
                    id: w.id,
                    geometry: w.geometry,
                    root: w.root.filtered(&keep)?,
                })
            })
            .collect();
        let focused_pane = self.focused_pane.and_then(|p| {
            if windows.iter().any(|w| w.root.is_active(p)) {
                Some(p)
            } else {
                windows.first().map(|w| w.root.first_active())
            }
        });
        Self {
            version: self.version,
            windows,
            focused_pane,
        }
    }
}
