use crate::{
    Axis, DeviceClass, Layout, LayoutError, LayoutWindow, Node, Pane, Result, SavedGeometry,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Tabs,
    TwoColumns,
    TwoRows,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutOp {
    Activate {
        pane: u32,
    },
    Move {
        pane: u32,
        group: u32,
        index: usize,
    },
    Detach {
        pane: u32,
        window: u32,
        group: u32,
        geometry: Option<SavedGeometry>,
    },
    Split {
        pane: u32,
        group: u32,
        split_id: u32,
        new_group: u32,
        axis: Axis,
        ratio_bp: u16,
        after: bool,
    },
    MergeWindow {
        window: u32,
        group: u32,
        index: usize,
    },
    Resize {
        split: u32,
        ratio_bp: u16,
    },
    ClosePane {
        pane: u32,
    },
    Arrange(Preset),
}

fn node_mut(root: &mut Node, id: u32) -> Option<&mut Node> {
    if root.id() == id {
        return Some(root);
    }
    match root {
        Node::Split { first, second, .. } => node_mut(first, id).or_else(|| node_mut(second, id)),
        _ => None,
    }
}

fn group_for(root: &Node, pane: u32) -> Option<u32> {
    match root {
        Node::Group { id, tabs, .. } => tabs.iter().any(|p| p.id == pane).then_some(*id),
        Node::Split { first, second, .. } => {
            group_for(first, pane).or_else(|| group_for(second, pane))
        }
    }
}

impl Layout {
    /// Reuse pane IDs, focus hints and anchors. A/B are put in separate groups when
    /// possible. Groups are rebuilt, so a preset is explicitly applied, never inferred.
    pub fn from_preset(preset: Preset, panes: Vec<Pane>) -> Result<Self> {
        if panes.is_empty() {
            return Ok(Self::default());
        }
        let first = panes[0].id;
        let mut layout = Self {
            windows: vec![LayoutWindow {
                id: 1,
                root: Node::Group {
                    id: 1,
                    active: first,
                    tabs: panes,
                },
                geometry: None,
            }],
            focused_pane: Some(first),
            ..Self::default()
        };
        layout.validate()?;
        layout.arrange(preset)?;
        layout.validate()?;
        Ok(layout)
    }

    fn arrange(&mut self, preset: Preset) -> Result<()> {
        let mut tabs: Vec<_> = self.panes().into_iter().cloned().collect();
        if tabs.is_empty() {
            return Ok(());
        }
        let old = self
            .windows
            .iter()
            .find(|w| self.focused_pane.is_some_and(|id| w.root.is_active(id)))
            .unwrap_or(&self.windows[0]);
        let (id, geometry) = (old.id, old.geometry);
        let focus = self.focused_pane;
        let group = |id, tabs: Vec<Pane>| Node::Group {
            id,
            active: focus
                .filter(|p| tabs.iter().any(|t| t.id == *p))
                .unwrap_or(tabs[0].id),
            tabs,
        };
        let root = if preset == Preset::Tabs || tabs.len() == 1 {
            group(1, tabs)
        } else {
            let server = tabs[0].server_id.clone();
            let (a, b) = if tabs.iter().all(|p| p.server_id == server) {
                let rest = tabs.split_off(1);
                (tabs, rest)
            } else {
                tabs.into_iter().partition(|p| p.server_id == server)
            };
            Node::Split {
                id: 3,
                ratio_bp: 5000,
                axis: if preset == Preset::TwoColumns {
                    Axis::Horizontal
                } else {
                    Axis::Vertical
                },
                first: Box::new(group(1, a)),
                second: Box::new(group(2, b)),
            }
        };
        self.windows = vec![LayoutWindow { id, geometry, root }];
        Ok(())
    }

    /// Logical candidates for a particular native window, not a visibility signal.
    /// Folding the viewport or narrowing a split never rewrites the saved desktop tree.
    pub fn presented_panes(
        &self,
        window: u32,
        width_dip: u32,
        device: DeviceClass,
    ) -> Result<Vec<u32>> {
        self.validate()?;
        let root = &self
            .windows
            .iter()
            .find(|w| w.id == window)
            .ok_or(LayoutError::NotFound)?
            .root;
        let focus = self.focused_pane;
        let mut result = vec![];
        fn show(n: &Node, width: u32, focus: Option<u32>, out: &mut Vec<u32>) {
            match n {
                Node::Group { active, .. } => out.push(*active),
                Node::Split {
                    axis,
                    ratio_bp,
                    first,
                    second,
                    ..
                } => {
                    if *axis == Axis::Horizontal && width < 720 {
                        out.push(
                            focus
                                .filter(|p| n.is_active(*p))
                                .unwrap_or_else(|| n.first_active()),
                        );
                    } else if *axis == Axis::Horizontal {
                        let a = ((u64::from(width) * u64::from(*ratio_bp) / 10000) as u32)
                            .clamp(320, width - 320);
                        show(first, a, focus, out);
                        show(second, width - a, focus, out);
                    } else {
                        show(first, width, focus, out);
                        show(second, width, focus, out);
                    }
                }
            }
        }
        if width_dip > 0 {
            if device == DeviceClass::Mobile && width_dip < 720 {
                result.push(
                    focus
                        .filter(|p| root.is_active(*p))
                        .unwrap_or_else(|| root.first_active()),
                );
            } else {
                show(root, width_dip, focus, &mut result);
            }
        }
        Ok(result)
    }

    fn target(&mut self, id: u32) -> Result<&mut Node> {
        self.windows
            .iter_mut()
            .find_map(|w| node_mut(&mut w.root, id))
            .ok_or(LayoutError::NotFound)
    }
    fn source(&self, pane: u32) -> Result<u32> {
        self.windows
            .iter()
            .find_map(|w| group_for(&w.root, pane))
            .ok_or(LayoutError::NotFound)
    }

    fn take(&mut self, pane: u32) -> Result<Pane> {
        let value = self
            .panes()
            .into_iter()
            .find(|p| p.id == pane)
            .cloned()
            .ok_or(LayoutError::NotFound)?;
        *self = self.filtered(|p| p.id != pane);
        Ok(value)
    }

    fn insert(&mut self, group: u32, index: usize, pane: Pane) -> Result<()> {
        let Node::Group { tabs, active, .. } = self.target(group)? else {
            return Err(LayoutError::Invalid("expected a group"));
        };
        if index > tabs.len() {
            return Err(LayoutError::Invalid("tab index out of bounds"));
        }
        let id = pane.id;
        tabs.insert(index, pane);
        *active = id;
        self.focused_pane = Some(id);
        Ok(())
    }

    /// Atomic in-memory edit: invalid gestures never leave an empty group or partial move.
    /// ClosePane must be issued only after native/page unsaved-input confirmation.
    pub fn apply(&mut self, op: LayoutOp) -> Result<()> {
        self.validate()?;
        let mut next = self.clone();
        next.edit(op)?;
        next.validate()?;
        *self = next;
        Ok(())
    }

    fn edit(&mut self, op: LayoutOp) -> Result<()> {
        match op {
            LayoutOp::Activate { pane } => {
                let id = self.source(pane)?;
                if let Node::Group { active, .. } = self.target(id)? {
                    *active = pane;
                }
                self.focused_pane = Some(pane);
            }
            LayoutOp::Move { pane, group, index } => {
                let item = if self.source(pane)? == group {
                    let Node::Group { tabs, .. } = self.target(group)? else {
                        return Err(LayoutError::NotFound);
                    };
                    let i = tabs
                        .iter()
                        .position(|p| p.id == pane)
                        .ok_or(LayoutError::NotFound)?;
                    tabs.remove(i)
                } else {
                    self.take(pane)?
                };
                self.insert(group, index, item)?;
            }
            LayoutOp::Detach {
                pane,
                window,
                group,
                geometry,
            } => {
                if self.windows.iter().any(|w| w.id == window) || self.target(group).is_ok() {
                    return Err(LayoutError::Invalid("detach needs fresh IDs"));
                }
                let root = Node::group(group, self.take(pane)?);
                self.windows.push(LayoutWindow {
                    id: window,
                    geometry,
                    root,
                });
                self.focused_pane = Some(pane);
            }
            LayoutOp::Split {
                pane,
                group,
                split_id,
                new_group,
                axis,
                ratio_bp,
                after,
            } => {
                if self.target(split_id).is_ok() || self.target(new_group).is_ok() {
                    return Err(LayoutError::Invalid("split needs fresh node IDs"));
                }
                let sibling = Node::group(new_group, self.take(pane)?);
                let root = self.target(group)?;
                if !matches!(root, Node::Group { .. }) {
                    return Err(LayoutError::Invalid("expected a group"));
                }
                let old = root.clone();
                let (a, b) = if after {
                    (old, sibling)
                } else {
                    (sibling, old)
                };
                *root = Node::Split {
                    id: split_id,
                    axis,
                    ratio_bp,
                    first: Box::new(a),
                    second: Box::new(b),
                };
                self.focused_pane = Some(pane);
            }
            LayoutOp::MergeWindow {
                window,
                group,
                index,
            } => {
                let i = self
                    .windows
                    .iter()
                    .position(|w| w.id == window)
                    .ok_or(LayoutError::NotFound)?;
                let source = self.windows.remove(i);
                let active = self
                    .focused_pane
                    .filter(|p| source.root.is_active(*p))
                    .unwrap_or_else(|| source.root.first_active());
                let Node::Group {
                    tabs,
                    active: target,
                    ..
                } = self.target(group)?
                else {
                    return Err(LayoutError::Invalid("expected a group in another window"));
                };
                if index > tabs.len() {
                    return Err(LayoutError::Invalid("tab index out of bounds"));
                }
                let mut moved = vec![];
                source.root.visit(&mut |p| moved.push(p.clone()));
                tabs.splice(index..index, moved);
                *target = active;
                self.focused_pane = Some(active);
            }
            LayoutOp::Resize {
                split,
                ratio_bp: bp,
            } => {
                let Node::Split { ratio_bp, .. } = self.target(split)? else {
                    return Err(LayoutError::Invalid("expected a split"));
                };
                *ratio_bp = bp;
            }
            LayoutOp::ClosePane { pane } => {
                self.take(pane)?;
            }
            LayoutOp::Arrange(preset) => {
                self.arrange(preset)?;
            }
        }
        Ok(())
    }
}
