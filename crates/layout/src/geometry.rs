use crate::{LayoutError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Native desktop pixels in virtual-screen coordinates. Negative origins are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    fn valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 131072
            && self.height <= 131072
            && i64::from(self.x) + i64::from(self.width) <= i64::from(i32::MAX)
            && i64::from(self.y) + i64::from(self.height) <= i64::from(i32::MAX)
    }
    fn overlap(self, other: Self) -> i64 {
        fn extent(a: i32, w: u32, b: i32, h: u32) -> i64 {
            ((i64::from(a) + i64::from(w)).min(i64::from(b) + i64::from(h)) - i64::from(a.max(b)))
                .max(0)
        }
        extent(self.x, self.width, other.x, other.width)
            * extent(self.y, self.height, other.y, other.height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// Host-assigned persistent display key, not an enumeration index or display name.
    pub id: u32,
    pub work_area: PixelRect,
    pub dpi: u16,
    pub primary: bool,
}

fn validate_monitors(monitors: &[Monitor]) -> Result<()> {
    if monitors.is_empty() || monitors.len() > 64 {
        return Err(LayoutError::Invalid("no usable display topology"));
    }
    let mut ids = BTreeSet::new();
    for m in monitors {
        if m.id == 0 || !ids.insert(m.id) || !m.work_area.valid() || !(48..=960).contains(&m.dpi) {
            return Err(LayoutError::Invalid("invalid monitor"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedGeometry {
    pub monitor: u32,
    pub x_dip: i32,
    pub y_dip: i32,
    pub width_dip: u32,
    pub height_dip: u32,
}

fn scaled(value: i64, num: u16, den: u16) -> i64 {
    let n = value * i64::from(num);
    (n + n.signum() * i64::from(den / 2)) / i64::from(den)
}

impl SavedGeometry {
    pub fn validate(self) -> Result<()> {
        if self.monitor == 0
            || self.x_dip.unsigned_abs() > 262144
            || self.y_dip.unsigned_abs() > 262144
            || !(1..=262144).contains(&self.width_dip)
            || !(1..=262144).contains(&self.height_dip)
        {
            return Err(LayoutError::Invalid("geometry out of bounds"));
        }
        Ok(())
    }

    /// Off-screen windows use the primary display. Only logical offsets, not stale desktop
    /// origins, survive removal, rearrangement or mixed scaling of monitors.
    pub fn capture(rect: PixelRect, monitors: &[Monitor]) -> Result<Self> {
        validate_monitors(monitors)?;
        if !rect.valid() {
            return Err(LayoutError::Invalid("invalid window bounds"));
        }
        let monitor = monitors
            .iter()
            .max_by_key(|m| {
                (
                    rect.overlap(m.work_area),
                    m.primary,
                    std::cmp::Reverse(m.id),
                )
            })
            .ok_or(LayoutError::NotFound)?;
        let area = monitor.work_area;
        let dip = |p| scaled(p, 96, monitor.dpi);
        let geometry = Self {
            monitor: monitor.id,
            x_dip: dip(i64::from(rect.x) - i64::from(area.x)).clamp(-262144, 262144) as i32,
            y_dip: dip(i64::from(rect.y) - i64::from(area.y)).clamp(-262144, 262144) as i32,
            width_dip: dip(i64::from(rect.width)).max(1) as u32,
            height_dip: dip(i64::from(rect.height)).max(1) as u32,
        };
        geometry.validate()?;
        Ok(geometry)
    }

    /// Native hosts call this before every window restore and after display/DPI changes.
    /// Clamps the whole window, even when the new work area is below the usual minimum.
    pub fn restore(self, monitors: &[Monitor]) -> Result<(u32, PixelRect)> {
        self.validate()?;
        validate_monitors(monitors)?;
        let m = monitors
            .iter()
            .find(|m| m.id == self.monitor)
            .or_else(|| monitors.iter().find(|m| m.primary))
            .unwrap_or(&monitors[0]);
        let area = m.work_area;
        let px = |v| scaled(v, m.dpi, 96);
        let w = px(i64::from(self.width_dip))
            .max(px(320))
            .min(i64::from(area.width));
        let h = px(i64::from(self.height_dip))
            .max(px(240))
            .min(i64::from(area.height));
        let x = i64::from(area.x) + px(i64::from(self.x_dip)).clamp(0, i64::from(area.width) - w);
        let y = i64::from(area.y) + px(i64::from(self.y_dip)).clamp(0, i64::from(area.height) - h);
        Ok((
            m.id,
            PixelRect {
                x: x as i32,
                y: y as i32,
                width: w as u32,
                height: h as u32,
            },
        ))
    }
}
