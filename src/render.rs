//! Orbit Glass: premultiplied BGRA -> Direct2D/DirectWrite -> UpdateLayeredWindow.
//! No desktop capture, color keys, GDI text, or window regions in this pipeline.
use crate::{
    config::{CategoryDisplayMode, Config, IconStyle},
    design,
    hit::Hit,
    icons::draw_icon,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, SyncSender};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, GENERIC_READ, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::{
    ExtractIconExW, IShellLinkW, SHGetFileInfoW, ShellLink, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, UpdateLayeredWindow, DI_NORMAL, ULW_ALPHA,
};
use windows_numerics::{Matrix3x2, Vector2};

pub struct RingGeom {
    pub cx: f32,
    pub cy: f32,
    pub r_mid: f32,
    pub stroke: f32,
    pub n: usize,
}
impl RingGeom {
    pub fn center_angle(&self, qi: usize) -> f32 {
        -45.0 + qi as f32 * 360.0 / self.n.max(1) as f32
    }
    pub fn r_disc(&self) -> f32 {
        self.r_mid + self.stroke / 2.0
    }
    pub fn r_chip(&self) -> f32 {
        (self.r_mid - self.stroke / 2.0 - 24.0).max(36.0)
    }
}
pub const PANEL_HEADER: f32 = 58.0;
pub const PANEL_FOOTER: f32 = 32.0;
pub const ARC_GAP_DEG: f32 = 4.0;

fn resolve_system_icon_path(source: &str) -> String {
    let mut expanded = source.to_owned();
    for (key, value) in std::env::vars() {
        expanded = expanded.replace(&format!("%{key}%"), &value);
    }
    if expanded.eq_ignore_ascii_case("ms-screenclip:") {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let tool = std::path::PathBuf::from(&root)
                .join("System32")
                .join("SnippingTool.exe");
            if tool.is_file() {
                return tool.to_string_lossy().into_owned();
            }
            // Windows 11 can host screen clipping in Client.Core instead of System32.
            let host = std::path::PathBuf::from(&root)
                .join("SystemApps")
                .join("MicrosoftWindows.Client.Core_cw5n1h2txyewy")
                .join("ScreenClippingHost.exe");
            if host.is_file() {
                return host.to_string_lossy().into_owned();
            }
        }
    }
    let candidate = std::path::Path::new(&expanded);
    if !candidate.is_file() && candidate.components().count() == 1 {
        let mut dirs = Vec::new();
        if let Some(root) = std::env::var_os("SystemRoot") {
            let root = std::path::PathBuf::from(root);
            dirs.push(root.join("System32"));
            dirs.push(root);
        }
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        for dir in dirs {
            let file = dir.join(&expanded);
            if file.is_file() {
                return file.to_string_lossy().into_owned();
            }
        }
    }
    expanded
}

/// Shortcuts return a Shell overlay arrow with their displayed icon in some
/// Windows configurations. Load the shortcut's own icon resource or target
/// directly so the panel displays only the icon itself.
fn resolve_shortcut_icon_source(path: &str) -> Option<(String, i32)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let path_w = crate::sys::wide(path);
        persist.Load(PCWSTR(path_w.as_ptr()), STGM_READ).ok()?;

        let mut icon_path = [0u16; 260];
        let mut icon_index = 0;
        if link
            .GetIconLocation(&mut icon_path, &mut icon_index)
            .is_ok()
        {
            let end = icon_path
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(icon_path.len());
            if end > 0 {
                return Some((String::from_utf16_lossy(&icon_path[..end]), icon_index));
            }
        }

        let mut target_path = [0u16; 260];
        let mut find_data = windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
        link.GetPath(&mut target_path, &mut find_data, 0).ok()?;
        let end = target_path
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(target_path.len());
        (end > 0).then(|| (String::from_utf16_lossy(&target_path[..end]), 0))
    }
}

pub struct PanelLayout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub content_h: f32,
    pub cols: usize,
    pub scroll_max: f32,
}
impl PanelLayout {
    pub fn item_cell(&self, cfg: &Config, i: usize, scroll: f32) -> (f32, f32, f32, f32) {
        let cw = cfg.icon_size + 40.0;
        let ch = cfg.icon_size + 46.0;
        (
            self.x + cfg.panel_padding + (i % self.cols) as f32 * (cw + cfg.item_gap),
            self.y + PANEL_HEADER + (i / self.cols) as f32 * (ch + cfg.row_gap) - scroll,
            cw,
            ch,
        )
    }
    pub fn viewport(&self) -> (f32, f32, f32, f32) {
        (
            self.x + 8.0,
            self.y + PANEL_HEADER,
            self.w - 16.0,
            (self.h - PANEL_HEADER - PANEL_FOOTER).max(1.0),
        )
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        rounded_contains(x, y, self.x, self.y, self.w, self.h, design::PANEL_RADIUS)
    }
}
pub fn rounded_contains(x: f32, y: f32, l: f32, t: f32, w: f32, h: f32, r: f32) -> bool {
    design::g3_contains(x, y, l, t, w, h, r)
}
pub fn layout_panel(
    cfg: &Config,
    count: usize,
    g: &RingGeom,
    sw: f32,
    sh: f32,
    _qi: usize,
) -> PanelLayout {
    let cw = cfg.icon_size + 40.0;
    let ch = cfg.icon_size + 46.0;
    let fit = ((sw - 32.0 - 2.0 * cfg.panel_padding + cfg.item_gap) / (cw + cfg.item_gap))
        .floor()
        .max(1.0) as usize;
    let cols = count.clamp(1, cfg.max_columns.max(1)).min(fit);
    let rows = count.div_ceil(cols).max(1);
    let w = (2.0 * cfg.panel_padding + cols as f32 * cw + (cols - 1) as f32 * cfg.item_gap)
        .max(328.0)
        .min((sw - 24.0).max(64.0));
    let content_h = rows as f32 * ch + (rows - 1) as f32 * cfg.row_gap + 8.0;
    let below = sh - (g.cy + g.r_disc() + design::POPUP_GAP) - design::EDGE;
    let above = g.cy - g.r_disc() - design::POPUP_GAP - design::EDGE;
    // 靠近底部时把面板放到圆环上方，避免面板覆盖整个时钟。
    let on_top = below < 156.0 && above > below;
    let available = (if on_top { above } else { below }).max(130.0);
    let h = (PANEL_HEADER + content_h + PANEL_FOOTER)
        .min((sh * cfg.max_height_ratio).max(156.0))
        .min(available)
        .min((sh - 24.0).max(64.0));
    let x = (g.cx - w / 2.0).clamp(12.0, (sw - w - 12.0).max(12.0));
    let preferred_y = if on_top {
        g.cy - g.r_disc() - design::POPUP_GAP - h
    } else {
        g.cy + g.r_disc() + design::POPUP_GAP
    };
    let y = preferred_y.clamp(12.0, (sh - h - 12.0).max(12.0));
    PanelLayout {
        x,
        y,
        w,
        h,
        content_h,
        cols,
        scroll_max: (content_h - (h - PANEL_HEADER - PANEL_FOOTER)).max(0.0),
    }
}
pub struct SceneState<'a> {
    pub cfg: &'a Config,
    pub geom: &'a RingGeom,
    pub screen_w: f32,
    pub screen_h: f32,
    pub expanded: Option<usize>,
    pub scroll: f32,
    pub edit_mode: bool,
    /// 正在拖动面板里的一条收藏，可落到其他分类上。
    pub dragging_item: bool,
    pub hover: Hit,
    pub panel_alpha: f32,
    pub panel_scale: f32,
    pub drop_hot: bool,
    pub status: Option<&'a str>,
    pub resources: crate::sys::ResourceUsage,
    pub second_phase: f32,
    pub local_time_seconds: f32,
    pub environment: Option<&'a crate::environment::EnvironmentSnapshot>,
}
/// Work-area coordinates; includes antialiasing and shadow margins.
pub fn scene_bounds(st: &SceneState) -> RECT {
    let radius = st.geom.r_disc() + 12.0;
    let mut bounds = RECT {
        left: (st.geom.cx - radius).floor() as i32,
        top: (st.geom.cy - radius).floor() as i32,
        right: (st.geom.cx + radius).ceil() as i32,
        bottom: (st.geom.cy + radius).ceil() as i32,
    };
    if let Some(q) = st.expanded.and_then(|qi| st.cfg.quadrants.get(qi)) {
        let panel = layout_panel(st.cfg, q.items.len(), st.geom, st.screen_w, st.screen_h, 0);
        bounds.left = bounds.left.min((panel.x - 12.0).floor() as i32);
        bounds.top = bounds.top.min((panel.y - 12.0).floor() as i32);
        bounds.right = bounds.right.max((panel.x + panel.w + 12.0).ceil() as i32);
        bounds.bottom = bounds.bottom.max((panel.y + panel.h + 12.0).ceil() as i32);
    }
    bounds.left = bounds.left.max(0);
    bounds.top = bounds.top.max(0);
    bounds.right = bounds.right.min(st.screen_w.ceil() as i32);
    bounds.bottom = bounds.bottom.min(st.screen_h.ceil() as i32);
    bounds
}
fn ring_layer_spec(st: &SceneState) -> (i32, i32, i32, i32) {
    let radius = st.geom.r_disc() + 12.0;
    let origin_x = (st.geom.cx - radius).floor() as i32;
    let origin_y = (st.geom.cy - radius).floor() as i32;
    let width = ((st.geom.cx + radius).ceil() as i32 - origin_x).max(1);
    let height = ((st.geom.cy + radius).ceil() as i32 - origin_y).max(1);
    (origin_x, origin_y, width, height)
}
fn panel_layer_spec(layout: &PanelLayout) -> (i32, i32, i32, i32) {
    let origin_x = (layout.x - 12.0).floor() as i32;
    let origin_y = (layout.y - 12.0).floor() as i32;
    let width = (layout.w + 24.0).ceil() as i32;
    let height = (layout.h + 24.0).ceil() as i32;
    (origin_x, origin_y, width.max(1), height.max(1))
}
fn mix(hash: u64, value: u64) -> u64 {
    hash.wrapping_mul(0x100000001b3) ^ value
}
fn mix_str(mut hash: u64, text: &str) -> u64 {
    hash = mix(hash, text.len() as u64);
    for byte in text.as_bytes() {
        hash = mix(hash, *byte as u64);
    }
    hash
}
#[cfg(test)]
const SECOND_HAND_SIZE: i32 = 16;
fn face_layer_spec(st: &SceneState) -> (i32, i32, i32, i32) {
    let radius = st.geom.r_chip() + 12.0;
    let origin_x = (st.geom.cx - radius).floor() as i32;
    let origin_y = (st.geom.cy - radius).floor() as i32;
    let width = ((st.geom.cx + radius).ceil() as i32 - origin_x).max(1);
    let height = ((st.geom.cy + radius).ceil() as i32 - origin_y).max(1);
    (origin_x, origin_y, width, height)
}
fn second_hand_center(st: &SceneState) -> (f32, f32) {
    let radius = st.geom.r_chip() - 18.0;
    let angle = st.second_phase.rem_euclid(60.0) * std::f32::consts::TAU / 60.0
        - std::f32::consts::FRAC_PI_2;
    (
        st.geom.cx + radius * angle.cos(),
        st.geom.cy + radius * angle.sin(),
    )
}
#[cfg(test)]
fn second_hand_origin(st: &SceneState) -> (i32, i32) {
    let (x, y) = second_hand_center(st);
    let half = (SECOND_HAND_SIZE / 2) as f32;
    ((x - half).round() as i32, (y - half).round() as i32)
}
fn shell_signature(st: &SceneState, icons: &HashMap<String, Option<Vec<u8>>>) -> u64 {
    // Outer ring only. The center face and the second hand are separate batches.
    let mut hash = 0xcbf29ce484222325u64;
    hash = mix(hash, st.geom.r_mid.to_bits() as u64);
    hash = mix(hash, st.geom.stroke.to_bits() as u64);
    hash = mix(hash, st.geom.n as u64);
    hash = mix(hash, st.cfg.opacity.to_bits() as u64);
    hash = mix(
        hash,
        match st.cfg.category_display_mode {
            CategoryDisplayMode::Icon => 0,
            CategoryDisplayMode::Text => 1,
            CategoryDisplayMode::Both => 2,
        },
    );
    hash = mix(
        hash,
        match st.hover {
            Hit::Quadrant(index) => index as u64 + 1,
            _ => 0,
        },
    );
    hash = mix(hash, st.expanded.unwrap_or(usize::MAX) as u64);
    hash = mix(hash, u64::from(st.dragging_item));
    for quadrant in &st.cfg.quadrants {
        hash = mix_str(hash, &quadrant.label);
        hash = mix_str(hash, &quadrant.kind);
        hash = mix_str(hash, &quadrant.category_icon);
        if let Some(path) = crate::icons::custom_icon_path(&quadrant.category_icon) {
            let ready = match icons.get(path) {
                None => 0,
                Some(None) => 1,
                Some(Some(_)) => 2,
            };
            hash = mix(hash, ready);
        }
    }
    hash
}
fn face_signature(st: &SceneState) -> u64 {
    // Center disc: weather art, daylight wedge, clock and resource rings.
    // Weather does not animate; this changes only when the snapshot or the
    // clock/resource reading changes.
    let mut hash = 0x9e3779b185ebca87u64;
    hash = mix(hash, st.geom.r_mid.to_bits() as u64);
    hash = mix(hash, st.geom.stroke.to_bits() as u64);
    hash = mix(hash, st.cfg.opacity.to_bits() as u64);
    hash = mix(hash, (st.resources.cpu * 2.0).round() as i64 as u64);
    hash = mix(hash, (st.resources.memory * 2.0).round() as i64 as u64);
    hash = mix(hash, (st.local_time_seconds as u64) / 60);
    hash = mix_str(hash, &st.cfg.clock_text());
    if let Some(weather) = st.environment {
        hash = mix(hash, weather.weather_code as u64);
        hash = mix(hash, weather.cloud_cover.to_bits() as u64);
        hash = mix(hash, weather.wind_speed_kmh.to_bits() as u64);
        hash = mix(hash, weather.wind_direction.to_bits() as u64);
        hash = mix(hash, u64::from(weather.is_day));
        hash = mix(hash, weather.sunrise_minute.unwrap_or(0) as u64);
        hash = mix(hash, weather.sunset_minute.unwrap_or(0) as u64);
    }
    hash
}
fn panel_signature(st: &SceneState, qi: usize, layout: &PanelLayout, icon_epoch: u64) -> u64 {
    let Some(quadrant) = st.cfg.quadrants.get(qi) else {
        return 0;
    };
    let mut hash = mix(0x84222325cbf29ce4, icon_epoch);
    hash = mix(hash, qi as u64);
    hash = mix(hash, layout.w.to_bits() as u64);
    hash = mix(hash, layout.h.to_bits() as u64);
    hash = mix(hash, layout.cols as u64);
    hash = mix(hash, layout.scroll_max.to_bits() as u64);
    hash = mix(hash, st.scroll.to_bits() as u64);
    hash = mix(hash, u64::from(st.edit_mode));
    hash = mix(hash, u64::from(st.drop_hot));
    hash = mix(hash, u64::from(st.dragging_item));
    hash = mix(
        hash,
        match st.cfg.icon_style {
            IconStyle::Original => 0,
            IconStyle::Unified => 1,
            IconStyle::Tinted => 2,
        },
    );
    hash = mix(hash, st.cfg.icon_size.to_bits() as u64);
    hash = mix(hash, st.cfg.item_gap.to_bits() as u64);
    hash = mix(hash, st.cfg.row_gap.to_bits() as u64);
    hash = mix(hash, st.cfg.panel_padding.to_bits() as u64);
    hash = mix(
        hash,
        match st.hover {
            Hit::Item { qi, index } => mix(mix(1, qi as u64), index as u64),
            Hit::ItemDelete { qi, index } => mix(mix(2, qi as u64), index as u64),
            Hit::PanelClose => 3,
            Hit::PanelEdit => 4,
            Hit::PanelBlank => 5,
            Hit::Quadrant(index) if st.dragging_item && st.expanded != Some(index) => {
                mix(6, index as u64)
            }
            _ => 0,
        },
    );
    // Open and close motion is a scaled blit of this bitmap, so the
    // timestamp stays out of the signature and the first reveal is one draw.
    hash = mix_str(hash, st.status.unwrap_or(""));
    hash = mix_str(hash, &quadrant.label);
    for item in &quadrant.items {
        hash = mix_str(hash, &item.name);
        hash = mix_str(hash, &item.kind);
        hash = mix_str(hash, item.icon_source());
    }
    hash
}
struct BackBuffer {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
    bits: *mut std::ffi::c_void,
}
impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}
fn clear_buffer(back: &BackBuffer) {
    let bytes = (back.w as usize).saturating_mul(back.h as usize).saturating_mul(4);
    unsafe { std::ptr::write_bytes(back.bits as *mut u8, 0, bytes) };
}
fn blit_premul(
    dst: &BackBuffer,
    dst_origin: (i32, i32),
    src: &BackBuffer,
    src_origin: (i32, i32),
    opacity: f32,
) {
    if src.w <= 0 || src.h <= 0 || dst.w <= 0 || dst.h <= 0 {
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.001 {
        return;
    }
    let scale = (opacity * 255.0).round() as u32;
    let world_left = src_origin.0.max(dst_origin.0);
    let world_top = src_origin.1.max(dst_origin.1);
    let world_right = (src_origin.0 + src.w).min(dst_origin.0 + dst.w);
    let world_bottom = (src_origin.1 + src.h).min(dst_origin.1 + dst.h);
    if world_left >= world_right || world_top >= world_bottom {
        return;
    }
    for world_y in world_top..world_bottom {
        let src_y = world_y - src_origin.1;
        let dst_y = world_y - dst_origin.1;
        let src_x0 = (world_left - src_origin.0) as usize;
        let dst_x0 = (world_left - dst_origin.0) as usize;
        let count = (world_right - world_left) as usize;
        let src_row = unsafe {
            std::slice::from_raw_parts(
                (src.bits as *const u8).add((src_y * src.w * 4) as usize),
                (src.w * 4) as usize,
            )
        };
        let dst_row = unsafe {
            std::slice::from_raw_parts_mut(
                (dst.bits as *mut u8).add((dst_y * dst.w * 4) as usize),
                (dst.w * 4) as usize,
            )
        };
        for index in 0..count {
            let src_at = (src_x0 + index) * 4;
            let dst_at = (dst_x0 + index) * 4;
            let pixel = if scale >= 255 {
                [
                    src_row[src_at],
                    src_row[src_at + 1],
                    src_row[src_at + 2],
                    src_row[src_at + 3],
                ]
            } else {
                [
                    (src_row[src_at] as u32 * scale / 255) as u8,
                    (src_row[src_at + 1] as u32 * scale / 255) as u8,
                    (src_row[src_at + 2] as u32 * scale / 255) as u8,
                    (src_row[src_at + 3] as u32 * scale / 255) as u8,
                ]
            };
            let inv = 255 - pixel[3] as u32;
            for channel in 0..4 {
                dst_row[dst_at + channel] =
                    (pixel[channel] as u32 + dst_row[dst_at + channel] as u32 * inv / 255) as u8;
            }
        }
    }
}
fn blit_premul_scaled(
    dst: &BackBuffer,
    dst_origin: (i32, i32),
    src: &BackBuffer,
    src_origin: (i32, i32),
    opacity: f32,
    scale: f32,
) {
    if (scale - 1.0).abs() < 0.004 {
        blit_premul(dst, dst_origin, src, src_origin, opacity);
        return;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let scale = scale.clamp(0.5, 1.2);
    if opacity <= 0.001 || src.w <= 1 || src.h <= 1 {
        return;
    }
    let cx = src_origin.0 as f32 + src.w as f32 * 0.5;
    let cy = src_origin.1 as f32 + src.h as f32 * 0.5;
    let half_w = src.w as f32 * scale * 0.5;
    let half_h = src.h as f32 * scale * 0.5;
    let left = (cx - half_w).floor() as i32;
    let top = (cy - half_h).floor() as i32;
    let right = (cx + half_w).ceil() as i32;
    let bottom = (cy + half_h).ceil() as i32;
    let world_left = left.max(dst_origin.0);
    let world_top = top.max(dst_origin.1);
    let world_right = right.min(dst_origin.0 + dst.w);
    let world_bottom = bottom.min(dst_origin.1 + dst.h);
    if world_left >= world_right || world_top >= world_bottom {
        return;
    }
    let src_pixels = unsafe {
        std::slice::from_raw_parts(src.bits as *const u8, (src.w * src.h * 4) as usize)
    };
    for world_y in world_top..world_bottom {
        let dst_y = world_y - dst_origin.1;
        let dst_row = unsafe {
            std::slice::from_raw_parts_mut(
                (dst.bits as *mut u8).add((dst_y * dst.w * 4) as usize),
                (dst.w * 4) as usize,
            )
        };
        let sy = (world_y as f32 + 0.5 - cy) / scale + src.h as f32 * 0.5 - 0.5;
        for world_x in world_left..world_right {
            let sx = (world_x as f32 + 0.5 - cx) / scale + src.w as f32 * 0.5 - 0.5;
            if sx < 0.0 || sy < 0.0 || sx >= src.w as f32 - 1.0 || sy >= src.h as f32 - 1.0 {
                continue;
            }
            let x0 = sx.floor() as i32;
            let y0 = sy.floor() as i32;
            let tx = sx - x0 as f32;
            let ty = sy - y0 as f32;
            let mut pixel = [0u8; 4];
            for channel in 0..4 {
                let sample = |x: i32, y: i32| -> f32 {
                    src_pixels[((y * src.w + x) * 4 + channel as i32) as usize] as f32
                };
                let value = sample(x0, y0) * (1.0 - tx) * (1.0 - ty)
                    + sample(x0 + 1, y0) * tx * (1.0 - ty)
                    + sample(x0, y0 + 1) * (1.0 - tx) * ty
                    + sample(x0 + 1, y0 + 1) * tx * ty;
                pixel[channel] = (value * opacity).round().clamp(0.0, 255.0) as u8;
            }
            let dst_at = ((world_x - dst_origin.0) * 4) as usize;
            let inv = 255 - pixel[3] as u32;
            for channel in 0..4 {
                dst_row[dst_at + channel] =
                    (pixel[channel] as u32 + dst_row[dst_at + channel] as u32 * inv / 255) as u8;
            }
        }
    }
}
fn copy_buffer(dst: &BackBuffer, src: &BackBuffer) {
    let bytes = (src.w as usize) * (src.h as usize) * 4;
    unsafe {
        std::ptr::copy_nonoverlapping(src.bits as *const u8, dst.bits as *mut u8, bytes);
    }
}
fn restore_hand(dst: &BackBuffer, src: &BackBuffer, origin: (i32, i32), center: (f32, f32)) {
    let pad = 8;
    let left = (center.0.floor() as i32 - pad).max(origin.0);
    let top = (center.1.floor() as i32 - pad).max(origin.1);
    let right = (center.0.ceil() as i32 + pad + 1).min(origin.0 + dst.w);
    let bottom = (center.1.ceil() as i32 + pad + 1).min(origin.1 + dst.h);
    if left >= right || top >= bottom {
        return;
    }
    let x0 = (left - origin.0) as usize;
    let width = (right - left) as usize * 4;
    for world_y in top..bottom {
        let row = (world_y - origin.1) as usize * dst.w as usize * 4;
        unsafe {
            std::ptr::copy_nonoverlapping(
                (src.bits as *const u8).add(row + x0 * 4),
                (dst.bits as *mut u8).add(row + x0 * 4),
                width,
            );
        }
    }
}
fn paint_second_hand(dst: &BackBuffer, origin: (i32, i32), center: (f32, f32)) {
    let (cx, cy) = center;
    let reach = 6;
    let left = (cx.floor() as i32 - reach).max(origin.0);
    let top = (cy.floor() as i32 - reach).max(origin.1);
    let right = (cx.ceil() as i32 + reach).min(origin.0 + dst.w);
    let bottom = (cy.ceil() as i32 + reach).min(origin.1 + dst.h);
    let circles = [
        (4.0_f32, 0.01_f32, 0.025, 0.06, 0.90),
        (2.8, 0.94, 0.97, 1.0, 0.98),
        (1.4, 0.28, 0.86, 0.91, 1.0),
    ];
    for world_y in top..bottom {
        let row = (world_y - origin.1) as usize * dst.w as usize * 4;
        for world_x in left..right {
            let px = world_x as f32 + 0.5;
            let py = world_y as f32 + 0.5;
            let dist = (px - cx).hypot(py - cy);
            let mut src = [0.0_f32; 4];
            for (radius, red, green, blue, alpha) in circles {
                let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let strength = alpha * coverage;
                let keep = 1.0 - strength;
                src[0] = blue * strength + src[0] * keep;
                src[1] = green * strength + src[1] * keep;
                src[2] = red * strength + src[2] * keep;
                src[3] = strength + src[3] * keep;
            }
            if src[3] <= 0.004 {
                continue;
            }
            let at = row + (world_x - origin.0) as usize * 4;
            let pixel = unsafe { std::slice::from_raw_parts_mut((dst.bits as *mut u8).add(at), 4) };
            let inv = 1.0 - src[3];
            for channel in 0..4 {
                let value = src[channel] + (pixel[channel] as f32 / 255.0) * inv;
                pixel[channel] = (value * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}
fn hand_mark(st: &SceneState) -> (i32, i32) {
    let (x, y) = second_hand_center(st);
    ((x * 8.0).round() as i32, (y * 8.0).round() as i32)
}
type IconKey = (String, IconStyle, usize);
type IconResult = (String, Option<Vec<u8>>);
struct Layer {
    back: BackBuffer,
    signature: u64,
    origin_x: i32,
    origin_y: i32,
}
#[derive(PartialEq)]
struct PresentKey {
    ring: u64,
    face: u64,
    panel: u64,
    alpha: i32,
    scale: i32,
    bounds: (i32, i32, i32, i32),
    ring_origin: (i32, i32),
    face_origin: (i32, i32),
    panel_origin: (i32, i32),
    ring_size: (i32, i32),
    face_size: (i32, i32),
    panel_size: (i32, i32),
}
#[derive(Hash, PartialEq, Eq)]
struct ArcKey {
    cx: u32,
    cy: u32,
    r: u32,
    a0: u32,
    a1: u32,
}
#[derive(Hash, PartialEq, Eq)]
struct DayKey {
    cx: u32,
    cy: u32,
    radius: u32,
    start: u32,
    end: u32,
}
#[derive(Hash, PartialEq, Eq)]
struct G3Key {
    w: u32,
    h: u32,
    r: u32,
}
#[derive(Hash, PartialEq, Eq)]
struct TextKey {
    text: String,
    format: usize,
    w: u32,
    h: u32,
}
pub struct Renderer {
    pub offset: (i32, i32),
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    rt: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    stroke: Option<ID2D1StrokeStyle>,
    /// Window-sized buffer used only when the ring and panel must be combined.
    back: Option<BackBuffer>,
    /// Static composite without the second hand. Hand frames restore from this.
    clean: Option<BackBuffer>,
    hand_mark: Option<(i32, i32)>,
    hand_center: Option<(f32, f32)>,
    ring_layer: Option<Layer>,
    face_layer: Option<Layer>,
    panel_layer: Option<Layer>,
    presented: Option<PresentKey>,
    /// Largest DC the software target has been bound to, used to drop it after collapse.
    target_pixels: i32,
    icon_epoch: u64,
    font_family: String,
    tabular: Option<IDWriteTypography>,
    clock: Option<IDWriteTextFormat>,
    clock_compact: Option<IDWriteTextFormat>,
    small: Option<IDWriteTextFormat>,
    name: Option<IDWriteTextFormat>,
    heading: Option<IDWriteTextFormat>,
    shell_icons: HashMap<IconKey, Option<ID2D1Bitmap>>,
    /// Decoded icon pixels survive render-target recreation, so opening a panel
    /// does not call back into the shell.
    icon_pixels: HashMap<String, Option<Vec<u8>>>,
    category_bitmaps: HashMap<String, Option<ID2D1Bitmap>>,
    pending_shell_icons: HashSet<String>,
    shell_icon_tx: SyncSender<IconResult>,
    shell_icon_rx: Receiver<IconResult>,
    arc_cache: RefCell<HashMap<ArcKey, ID2D1PathGeometry>>,
    day_cache: RefCell<HashMap<DayKey, ID2D1PathGeometry>>,
    g3_cache: RefCell<HashMap<G3Key, ID2D1PathGeometry>>,
    text_cache: RefCell<HashMap<TextKey, IDWriteTextLayout>>,
}
fn p(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}
fn rc(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn draw_category_bitmap(
    rt: &ID2D1DCRenderTarget,
    bitmap: &ID2D1Bitmap,
    x: f32,
    y: f32,
    size: f32,
    alpha: f32,
) {
    let rect = rc(x - size * 0.5, y - size * 0.5, size, size);
    unsafe {
        rt.DrawBitmap(
            bitmap,
            Some(&rect),
            alpha,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
}

fn load_image_pixels(path: &str) -> Option<Vec<u8>> {
    let ext = std::path::Path::new(path).extension()?.to_str()?;
    if !matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "tif" | "tiff" | "webp" | "ico"
    ) {
        return None;
    }
    const SIZE: u32 = 36;
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let name = crate::sys::wide(path);
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(name.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&converter, SIZE, SIZE, WICBitmapInterpolationModeFant)
            .ok()?;
        let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
        scaler
            .CopyPixels(std::ptr::null(), SIZE * 4, &mut pixels)
            .ok()?;
        Some(pixels)
    }
}

fn tint_icon_pixels(pixels: &[u8], qi: usize) -> Vec<u8> {
    let tint = [
        (0.58_f32, 0.82_f32, 1.0_f32),
        (0.78, 0.68, 1.0),
        (0.54, 0.92, 0.82),
        (1.0, 0.82, 0.62),
    ][qi % 4];
    let mut pixels = pixels.to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = pixel[3] as f32;
        if alpha == 0.0 {
            continue;
        }
        let b = pixel[0] as f32;
        let g = pixel[1] as f32;
        let r = pixel[2] as f32;
        let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        pixel[0] = (luminance * 0.72 + tint.2 * alpha * 0.28).min(alpha) as u8;
        pixel[1] = (luminance * 0.72 + tint.1 * alpha * 0.28).min(alpha) as u8;
        pixel[2] = (luminance * 0.72 + tint.0 * alpha * 0.28).min(alpha) as u8;
    }
    pixels
}
fn choose_ui_font(dw: &IDWriteFactory) -> String {
    let mut collection = None;
    if unsafe { dw.GetSystemFontCollection(&mut collection, false) }.is_err() {
        return "Segoe UI".into();
    }
    let Some(collection) = collection else {
        return "Segoe UI".into();
    };
    for name in ["MiSans", "Segoe UI Variable Text", "Segoe UI"] {
        let wide = crate::sys::wide(name);
        let mut index = 0u32;
        let mut exists = windows::core::BOOL(0);
        if unsafe { collection.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists) }
            .is_ok()
            && exists.as_bool()
        {
            return name.to_string();
        }
    }
    "Segoe UI".into()
}
fn c(rgb: (f32, f32, f32), a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb.0,
        g: rgb.1,
        b: rgb.2,
        a,
    }
}
const WHITE: (f32, f32, f32) = design::WHITE;
const INK: (f32, f32, f32) = design::GLASS;
const ACCENT: (f32, f32, f32) = design::ACCENT;
impl Renderer {
    pub fn new() -> Result<Self, String> {
        let d2d =
            unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| e.to_string())?;
        let dw = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| e.to_string())?;
        let (shell_icon_tx, shell_icon_rx) = mpsc::sync_channel(256);
        let font_family = choose_ui_font(&dw);
        let tabular = unsafe { dw.CreateTypography() }.ok().and_then(|typography| {
            unsafe {
                typography
                    .AddFontFeature(DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    })
                    .ok()?;
            }
            Some(typography)
        });
        Ok(Self {
            offset: (0, 0),
            d2d,
            dw,
            rt: None,
            brush: None,
            stroke: None,
            back: None,
            clean: None,
            hand_mark: None,
            hand_center: None,
            ring_layer: None,
            face_layer: None,
            panel_layer: None,
            presented: None,
            target_pixels: 0,
            icon_epoch: 0,
            font_family,
            tabular,
            clock: None,
            clock_compact: None,
            small: None,
            name: None,
            heading: None,
            shell_icons: HashMap::new(),
            icon_pixels: HashMap::new(),
            category_bitmaps: HashMap::new(),
            pending_shell_icons: HashSet::new(),
            shell_icon_tx,
            shell_icon_rx,
            arc_cache: RefCell::new(HashMap::new()),
            day_cache: RefCell::new(HashMap::new()),
            g3_cache: RefCell::new(HashMap::new()),
            text_cache: RefCell::new(HashMap::new()),
        })
    }
    fn format(
        &self,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        align: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat, String> {
        let font = crate::sys::wide(&self.font_family);
        let locale = crate::sys::wide("zh-CN");
        let f = unsafe {
            self.dw.CreateTextFormat(
                PCWSTR(font.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(locale.as_ptr()),
            )
        }
        .map_err(|e| e.to_string())?;
        unsafe {
            let _ = f.SetTextAlignment(align);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        Ok(f)
    }
    fn drop_software_target(&mut self) {
        // The software target keeps its high-water bitmap. Drop it after the panel
        // closes; decoded icon pixels stay, so the next frame does not touch the shell.
        self.rt = None;
        self.brush = None;
        self.shell_icons.clear();
        self.category_bitmaps.clear();
        self.target_pixels = 0;
    }
    fn ensure_target(&mut self) -> Result<(), String> {
        if self.rt.is_some() {
            return Ok(());
        }
        self.shell_icons.clear();
        self.category_bitmaps.clear();
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = unsafe { self.d2d.CreateDCRenderTarget(&props) }.map_err(|e| e.to_string())?;
        unsafe {
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        self.brush = Some(
            unsafe { rt.CreateSolidColorBrush(&c(WHITE, 1.0), None) }.map_err(|e| e.to_string())?,
        );
        if self.stroke.is_none() {
            self.stroke = Some(
                unsafe {
                    self.d2d.CreateStrokeStyle(
                        &D2D1_STROKE_STYLE_PROPERTIES {
                            startCap: D2D1_CAP_STYLE_ROUND,
                            endCap: D2D1_CAP_STYLE_ROUND,
                            dashCap: D2D1_CAP_STYLE_ROUND,
                            lineJoin: D2D1_LINE_JOIN_ROUND,
                            miterLimit: 10.0,
                            dashStyle: D2D1_DASH_STYLE_SOLID,
                            dashOffset: 0.0,
                        },
                        None,
                    )
                }
                .map_err(|e| e.to_string())?,
            );
        }
        if self.clock.is_none() {
            self.clock = Some(self.format(
                36.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?);
            self.clock_compact = Some(self.format(
                28.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?);
            // 玻璃上 12.5 及以下升一档：Caption 11.5 → Semibold。
            self.small = Some(self.format(
                11.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?);
            self.name = Some(self.format(
                13.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?);
            self.heading = Some(self.format(
                15.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?);
        }
        self.rt = Some(rt);
        Ok(())
    }
    fn create_dib(w: i32, h: i32) -> Result<BackBuffer, String> {
        if w <= 0 || h <= 0 {
            return Err("invalid buffer size".into());
        }
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err("CreateCompatibleDC failed".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp =
            match unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            {
                Ok(b) => b,
                Err(e) => {
                    unsafe {
                        let _ = DeleteDC(dc);
                    }
                    return Err(e.to_string());
                }
            };
        let old = unsafe { SelectObject(dc, HGDIOBJ(bmp.0)) };
        Ok(BackBuffer {
            dc,
            bmp,
            old,
            w,
            h,
            bits,
        })
    }
    fn ensure_frames(&mut self, w: i32, h: i32) -> Result<(), String> {
        if self.back.as_ref().is_none_or(|b| b.w != w || b.h != h) {
            self.back = Some(Self::create_dib(w, h)?);
        }
        if self.clean.as_ref().is_none_or(|b| b.w != w || b.h != h) {
            self.clean = Some(Self::create_dib(w, h)?);
        }
        Ok(())
    }
    fn bind_layer(
        &mut self,
        back: &BackBuffer,
        origin_x: i32,
        origin_y: i32,
    ) -> Result<ID2D1DCRenderTarget, String> {
        self.ensure_target()?;
        let rt = self.rt.as_ref().unwrap().clone();
        unsafe {
            rt.BindDC(
                back.dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: back.w,
                    bottom: back.h,
                },
            )
            .map_err(|e| e.to_string())?;
            rt.BeginDraw();
            rt.SetTransform(&Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: -(origin_x as f32),
                M32: -(origin_y as f32),
            });
            rt.Clear(Some(&c((0.0, 0.0, 0.0), 0.0)));
        }
        self.target_pixels = self.target_pixels.max(back.w.saturating_mul(back.h));
        Ok(rt)
    }
    fn end_draw(&mut self, rt: &ID2D1DCRenderTarget) -> Result<(), String> {
        if let Err(e) = unsafe { rt.EndDraw(None, None) } {
            self.drop_software_target();
            return Err(format!("D2D EndDraw: {e}"));
        }
        Ok(())
    }
    fn b(&self, rgb: (f32, f32, f32), alpha: f32) -> &ID2D1SolidColorBrush {
        let b = self.brush.as_ref().unwrap();
        unsafe {
            b.SetColor(&c(rgb, alpha.clamp(0.0, 1.0)));
        }
        b
    }
    fn ellipse(
        &self,
        rt: &ID2D1DCRenderTarget,
        x: f32,
        y: f32,
        r: f32,
        rgb: (f32, f32, f32),
        a: f32,
    ) {
        unsafe {
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: p(x, y),
                    radiusX: r,
                    radiusY: r,
                },
                self.b(rgb, a),
            );
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn ellipse_xy(
        &self,
        rt: &ID2D1DCRenderTarget,
        x: f32,
        y: f32,
        rx: f32,
        ry: f32,
        rgb: (f32, f32, f32),
        alpha: f32,
    ) {
        unsafe {
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: p(x, y),
                    radiusX: rx,
                    radiusY: ry,
                },
                self.b(rgb, alpha),
            );
        }
    }
    fn round(
        &self,
        rt: &ID2D1DCRenderTarget,
        r: D2D_RECT_F,
        radius: f32,
        rgb: (f32, f32, f32),
        a: f32,
    ) {
        if self.paint_g3(rt, r, radius, rgb, a, false) {
            return;
        }
        unsafe {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                self.b(rgb, a),
            );
        }
    }
    fn outline(
        &self,
        rt: &ID2D1DCRenderTarget,
        r: D2D_RECT_F,
        radius: f32,
        rgb: (f32, f32, f32),
        a: f32,
    ) {
        let inset = rc(r.left + 0.5, r.top + 0.5, r.right - r.left - 1.0, r.bottom - r.top - 1.0);
        let radius = (radius - 0.5).max(0.0);
        if self.paint_g3(rt, inset, radius, rgb, a, true) {
            return;
        }
        unsafe {
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: inset,
                    radiusX: radius,
                    radiusY: radius,
                },
                self.b(rgb, a),
                1.0,
                None,
            );
        }
    }
    fn paint_g3(
        &self,
        rt: &ID2D1DCRenderTarget,
        r: D2D_RECT_F,
        radius: f32,
        rgb: (f32, f32, f32),
        a: f32,
        stroke: bool,
    ) -> bool {
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let Some(geometry) = self.g3_geometry(w, h, radius) else {
            return false;
        };
        unsafe {
            let mut old = Matrix3x2::identity();
            rt.GetTransform(&mut old);
            rt.SetTransform(&(Matrix3x2::translation(r.left, r.top) * old));
            if stroke {
                rt.DrawGeometry(&geometry, self.b(rgb, a), 1.0, None);
            } else {
                rt.FillGeometry(&geometry, self.b(rgb, a), None);
            }
            rt.SetTransform(&old);
        }
        true
    }
    fn g3_geometry(&self, w: f32, h: f32, radius: f32) -> Option<ID2D1PathGeometry> {
        let wq = (w * 4.0).round() / 4.0;
        let hq = (h * 4.0).round() / 4.0;
        let rq = (radius * 4.0).round() / 4.0;
        if wq < 1.0 || hq < 1.0 {
            return None;
        }
        let key = G3Key {
            w: wq.to_bits(),
            h: hq.to_bits(),
            r: rq.to_bits(),
        };
        if let Some(geometry) = self.g3_cache.borrow().get(&key).cloned() {
            return Some(geometry);
        }
        let points = design::g3_contour(wq, hq, rq);
        if points.len() < 4 {
            return None;
        }
        let geometry = unsafe { self.d2d.CreatePathGeometry() }.ok()?;
        unsafe {
            let sink = geometry.Open().ok()?;
            sink.BeginFigure(p(points[0].0, points[0].1), D2D1_FIGURE_BEGIN_FILLED);
            for point in &points[1..] {
                sink.AddLine(p(point.0, point.1));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
        }
        let mut cache = self.g3_cache.borrow_mut();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, geometry.clone());
        Some(geometry)
    }
    fn text(
        &self,
        rt: &ID2D1DCRenderTarget,
        s: &str,
        r: D2D_RECT_F,
        f: &IDWriteTextFormat,
        rgb: (f32, f32, f32),
        a: f32,
    ) {
        let width = (r.right - r.left).max(1.0);
        let height = (r.bottom - r.top).max(1.0);
        if let Some(layout) = self.cached_text(s, f, width, height) {
            unsafe {
                rt.DrawTextLayout(
                    p(r.left, r.top),
                    &layout,
                    self.b(rgb, a),
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
            return;
        }
        let w = crate::sys::wide(s);
        unsafe {
            rt.DrawText(
                &w[..w.len() - 1],
                f,
                &r,
                self.b(rgb, a),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    fn cached_text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        let key = TextKey {
            text: text.to_owned(),
            format: format as *const IDWriteTextFormat as usize,
            w: width.to_bits(),
            h: height.to_bits(),
        };
        if let Some(layout) = self.text_cache.borrow().get(&key).cloned() {
            return Some(layout);
        }
        let wide = crate::sys::wide(text);
        let layout = unsafe {
            self.dw.CreateTextLayout(
                &wide[..wide.len() - 1],
                format,
                width,
                height,
            )
        }
        .ok()?;
        if self.is_tabular(format) {
            if let Some(typography) = &self.tabular {
                let _ = unsafe {
                    layout.SetTypography(
                        typography,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: (wide.len() - 1) as u32,
                        },
                    )
                };
            }
        }
        let mut cache = self.text_cache.borrow_mut();
        if cache.len() >= 96 {
            cache.clear();
        }
        cache.insert(key, layout.clone());
        Some(layout)
    }
    fn is_tabular(&self, format: &IDWriteTextFormat) -> bool {
        let raw = format.as_raw();
        self.clock.as_ref().is_some_and(|font| font.as_raw() == raw)
            || self.clock_compact
                .as_ref()
                .is_some_and(|font| font.as_raw() == raw)
    }
    fn text_glass(
        &self,
        rt: &ID2D1DCRenderTarget,
        s: &str,
        r: D2D_RECT_F,
        f: &IDWriteTextFormat,
        rgb: (f32, f32, f32),
        a: f32,
    ) {
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        let halo = design::HALO_A * a;
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            self.text(
                rt,
                s,
                rc(r.left + dx, r.top + dy, width, height),
                f,
                (0.0, 0.0, 0.0),
                halo,
            );
        }
        self.text(rt, s, r, f, rgb, a);
    }
    fn curved_category_text(
        &self,
        rt: &ID2D1DCRenderTarget,
        label: &str,
        g: &RingGeom,
        center_deg: f32,
        rgb: (f32, f32, f32),
    ) {
        let chars: Vec<char> = label.chars().collect();
        if chars.is_empty() {
            return;
        }
        let widths: Vec<f32> = chars
            .iter()
            .map(|ch| if ch.is_ascii() { 9.0 } else { 14.0 })
            .collect();
        let total: f32 = widths.iter().sum();
        let radius = g.r_mid;
        let direction = if center_deg.rem_euclid(360.0) < 180.0 {
            -1.0
        } else {
            1.0
        };
        let mut cursor = -total / 2.0;
        let mut old_transform = Matrix3x2::identity();
        unsafe { rt.GetTransform(&mut old_transform) };
        for (ch, advance) in chars.iter().zip(widths) {
            let offset = cursor + advance / 2.0;
            let angle = center_deg.to_radians() + direction * offset / radius;
            let x = g.cx + radius * angle.cos();
            let y = g.cy + radius * angle.sin();
            let tangent = center_deg
                + direction * 90.0
                + direction * offset / radius * 180.0 / std::f32::consts::PI;
            let center = Vector2 { X: x, Y: y };
            let transform = Matrix3x2::rotation_around(tangent, center) * old_transform;
            let glyph = ch.to_string();
            let wide = crate::sys::wide(&glyph);
            let rect = rc(x - 8.0, y - 9.0, 16.0, 18.0);
            let ink = if rgb == ACCENT {
                design::PRIMARY_A
            } else {
                design::SECONDARY_A
            };
            unsafe {
                rt.SetTransform(&transform);
                for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                    rt.DrawText(
                        &wide[..wide.len() - 1],
                        self.small.as_ref().unwrap(),
                        &rc(rect.left + dx, rect.top + dy, 16.0, 18.0),
                        self.b((0.0, 0.0, 0.0), design::HALO_A),
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
                rt.DrawText(
                    &wide[..wide.len() - 1],
                    self.small.as_ref().unwrap(),
                    &rect,
                    self.b(rgb, ink),
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                rt.SetTransform(&old_transform);
            }
            cursor += advance;
        }
    }
    #[allow(clippy::too_many_arguments)] // Shared layout/geometry inputs, kept explicit.
    fn arc(
        &self,
        rt: &ID2D1DCRenderTarget,
        g: &RingGeom,
        r: f32,
        a0: f32,
        a1: f32,
        width: f32,
        rgb: (f32, f32, f32),
        alpha: f32,
    ) {
        let Some(geo) = self.arc_geometry(g, r, a0, a1) else {
            return;
        };
        unsafe {
            rt.DrawGeometry(
                &geo,
                self.b(rgb, alpha),
                width,
                if width > 5.0 {
                    None
                } else {
                    self.stroke.as_ref()
                },
            );
        }
    }
    fn arc_geometry(
        &self,
        g: &RingGeom,
        radius: f32,
        a0: f32,
        a1: f32,
    ) -> Option<ID2D1PathGeometry> {
        let key = ArcKey {
            cx: g.cx.to_bits(),
            cy: g.cy.to_bits(),
            r: radius.to_bits(),
            a0: a0.to_bits(),
            a1: a1.to_bits(),
        };
        if let Some(geometry) = self.arc_cache.borrow().get(&key).cloned() {
            return Some(geometry);
        }
        let geometry = unsafe { self.d2d.CreatePathGeometry() }.ok()?;
        unsafe {
            let sink = geometry.Open().ok()?;
            sink.BeginFigure(
                p(g.cx + radius * a0.cos(), g.cy + radius * a0.sin()),
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: p(g.cx + radius * a1.cos(), g.cy + radius * a1.sin()),
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if a1 - a0 > std::f32::consts::PI {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
        }
        let mut cache = self.arc_cache.borrow_mut();
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, geometry.clone());
        Some(geometry)
    }

    fn day_sector(
        &self,
        rt: &ID2D1DCRenderTarget,
        g: &RingGeom,
        radius: f32,
        start: f32,
        end: f32,
    ) {
        let span = (end - start).rem_euclid(std::f32::consts::TAU);
        if span <= 0.001 || span >= std::f32::consts::TAU - 0.001 {
            return;
        }
        let Some(geometry) = self.day_geometry(g, radius, start, end, span) else {
            return;
        };
        unsafe {
            rt.FillGeometry(&geometry, self.b((0.25, 0.53, 0.76), 0.72), None);
        }
    }
    fn day_geometry(
        &self,
        g: &RingGeom,
        radius: f32,
        start: f32,
        end: f32,
        span: f32,
    ) -> Option<ID2D1PathGeometry> {
        let key = DayKey {
            cx: g.cx.to_bits(),
            cy: g.cy.to_bits(),
            radius: radius.to_bits(),
            start: start.to_bits(),
            end: end.to_bits(),
        };
        if let Some(geometry) = self.day_cache.borrow().get(&key).cloned() {
            return Some(geometry);
        }
        let geometry = unsafe { self.d2d.CreatePathGeometry() }.ok()?;
        unsafe {
            let sink = geometry.Open().ok()?;
            sink.BeginFigure(p(g.cx, g.cy), D2D1_FIGURE_BEGIN_FILLED);
            let steps = ((span * radius / 3.0).ceil() as usize).clamp(24, 240);
            for step in 0..=steps {
                let angle = start + span * step as f32 / steps as f32;
                sink.AddLine(p(
                    g.cx + radius * angle.cos(),
                    g.cy + radius * angle.sin(),
                ));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
        }
        let mut cache = self.day_cache.borrow_mut();
        if cache.len() >= 8 {
            cache.clear();
        }
        cache.insert(key, geometry.clone());
        Some(geometry)
    }
    pub fn draw(&mut self, st: &SceneState, hwnd: HWND) -> Result<(), String> {
        let bounds = scene_bounds(st);
        self.offset = (bounds.left, bounds.top);
        let bounds_w = bounds.right - bounds.left;
        let bounds_h = bounds.bottom - bounds.top;
        if bounds_w <= 0 || bounds_h <= 0 {
            return Ok(());
        }
        // Three cached batches: outer ring, center face, second-hand sprite.
        // A frame copies the batches that are already current and redraws only
        // the batch whose inputs changed. Collapsing still releases the large target.
        if st.expanded.is_none() {
            self.panel_layer = None;
            let (_, _, ring_w, ring_h) = ring_layer_spec(st);
            if self.target_pixels > ring_w.saturating_mul(ring_h) {
                self.drop_software_target();
            }
        }
        self.collect_icon_pixels();
        self.update_ring_layer(st)?;
        self.update_face_layer(st)?;
        self.update_panel_layer(st)?;

        let ring = self.ring_layer.as_ref().unwrap();
        let face = self.face_layer.as_ref().unwrap();
        let panel_origin = self
            .panel_layer
            .as_ref()
            .map(|layer| (layer.origin_x, layer.origin_y))
            .unwrap_or((0, 0));
        let panel_size = self
            .panel_layer
            .as_ref()
            .map(|layer| (layer.back.w, layer.back.h))
            .unwrap_or((0, 0));
        let key = PresentKey {
            ring: ring.signature,
            face: face.signature,
            panel: self.panel_layer.as_ref().map(|layer| layer.signature).unwrap_or(0),
            alpha: (st.panel_alpha * 1000.0).round() as i32,
            scale: (st.panel_scale * 1000.0).round() as i32,
            bounds: (bounds.left, bounds.top, bounds_w, bounds_h),
            ring_origin: (ring.origin_x, ring.origin_y),
            face_origin: (face.origin_x, face.origin_y),
            panel_origin,
            ring_size: (ring.back.w, ring.back.h),
            face_size: (face.back.w, face.back.h),
            panel_size,
        };
        let mark = hand_mark(st);
        let diagnostic = std::env::var_os("RING_DOCK_FRAME").is_some();
        let same_scene = self.presented.as_ref() == Some(&key);
        if same_scene && self.hand_mark == Some(mark) && !diagnostic {
            return Ok(());
        }
        self.ensure_frames(bounds_w, bounds_h)?;
        let origin = (bounds.left, bounds.top);
        if !same_scene {
            self.compose_static(origin, st);
            let clean = self.clean.as_ref().unwrap();
            let back = self.back.as_ref().unwrap();
            copy_buffer(back, clean);
        } else if let Some(previous) = self.hand_center {
            let clean = self.clean.as_ref().unwrap();
            let back = self.back.as_ref().unwrap();
            restore_hand(back, clean, origin, previous);
        }
        let back = self.back.as_ref().unwrap();
        paint_second_hand(back, origin, second_hand_center(st));
        let back = self.back.as_ref().unwrap();
        Self::publish(hwnd, back, bounds, st)?;
        self.presented = Some(key);
        self.hand_mark = Some(mark);
        self.hand_center = Some(second_hand_center(st));
        Ok(())
    }
    fn compose_static(&mut self, origin: (i32, i32), st: &SceneState) {
        let clean = self.clean.as_ref().unwrap();
        clear_buffer(clean);
        let ring = self.ring_layer.as_ref().unwrap();
        blit_premul(clean, origin, &ring.back, (ring.origin_x, ring.origin_y), 1.0);
        let face = self.face_layer.as_ref().unwrap();
        blit_premul(clean, origin, &face.back, (face.origin_x, face.origin_y), 1.0);
        if let Some(panel) = self.panel_layer.as_ref() {
            blit_premul_scaled(
                clean,
                origin,
                &panel.back,
                (panel.origin_x, panel.origin_y),
                st.panel_alpha,
                st.panel_scale,
            );
        }
    }
    fn publish(hwnd: HWND, back: &BackBuffer, bounds: RECT, st: &SceneState) -> Result<(), String> {
        if let Some(path) = std::env::var_os("RING_DOCK_FRAME") {
            let pixels = unsafe {
                std::slice::from_raw_parts(back.bits as *const u8, (back.w * back.h * 4) as usize)
            };
            let width = st.screen_w.ceil() as i32;
            let height = st.screen_h.ceil() as i32;
            let mut bytes = vec![0; (width * height * 4) as usize + 8];
            bytes[..4].copy_from_slice(&width.to_le_bytes());
            bytes[4..8].copy_from_slice(&height.to_le_bytes());
            for row in 0..back.h as usize {
                let target =
                    8 + ((row + bounds.top as usize) * width as usize + bounds.left as usize) * 4;
                let source = row * back.w as usize * 4;
                if target + back.w as usize * 4 <= bytes.len() {
                    bytes[target..target + back.w as usize * 4]
                        .copy_from_slice(&pixels[source..source + back.w as usize * 4]);
                }
            }
            let panel = st.expanded.and_then(|qi| {
                st.cfg.quadrants.get(qi).map(|q| {
                    let l = layout_panel(st.cfg, q.items.len(), st.geom, st.screen_w, st.screen_h, qi);
                    serde_json::json!({"x":l.x,"y":l.y,"w":l.w,"h":l.h,"scrollMax":l.scroll_max,"viewport":l.viewport(),"itemNames":q.items.iter().map(|item|&item.name).collect::<Vec<_>>(),"cells":(0..q.items.len()).map(|i|l.item_cell(st.cfg,i,st.scroll)).collect::<Vec<_>>()})
                })
            });
            let meta = serde_json::json!({"width":width,"height":height,"bufferWidth":back.w,"bufferHeight":back.h,"offset":[bounds.left,bounds.top],"center":[st.geom.cx,st.geom.cy],"radius":st.geom.r_mid,"outer":st.geom.r_disc(),"chip":st.geom.r_chip(),"expanded":st.expanded,"edit":st.edit_mode,"scroll":st.scroll,"panel":panel});
            let _ = std::fs::write(format!("{}.json", path.to_string_lossy()), meta.to_string());
            let _ = std::fs::write(path, bytes);
        }
        let (work_x, work_y, _, _) = deskpin::work_area();
        let dst = POINT {
            x: work_x + bounds.left,
            y: work_y + bounds.top,
        };
        let size = SIZE {
            cx: back.w,
            cy: back.h,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(back.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|e| format!("UpdateLayeredWindow: {e}"))
    }
    fn update_ring_layer(&mut self, st: &SceneState) -> Result<(), String> {
        let (origin_x, origin_y, width, height) = ring_layer_spec(st);
        let signature = shell_signature(st, &self.icon_pixels);
        let reuse = self.ring_layer.as_ref().is_some_and(|layer| {
            layer.signature == signature && layer.back.w == width && layer.back.h == height
        });
        if reuse {
            if let Some(layer) = self.ring_layer.as_mut() {
                layer.origin_x = origin_x;
                layer.origin_y = origin_y;
            }
            return Ok(());
        }
        let back = Self::create_dib(width, height)?;
        let rt = self.bind_layer(&back, origin_x, origin_y)?;
        self.realize_category_bitmaps(st, &rt);
        self.ring(&rt, st);
        self.end_draw(&rt)?;
        self.ring_layer = Some(Layer {
            back,
            signature,
            origin_x,
            origin_y,
        });
        Ok(())
    }
    fn update_face_layer(&mut self, st: &SceneState) -> Result<(), String> {
        let (origin_x, origin_y, width, height) = face_layer_spec(st);
        let signature = face_signature(st);
        let reuse = self.face_layer.as_ref().is_some_and(|layer| {
            layer.signature == signature && layer.back.w == width && layer.back.h == height
        });
        if reuse {
            if let Some(layer) = self.face_layer.as_mut() {
                layer.origin_x = origin_x;
                layer.origin_y = origin_y;
            }
            return Ok(());
        }
        let back = Self::create_dib(width, height)?;
        let rt = self.bind_layer(&back, origin_x, origin_y)?;
        self.face(&rt, st);
        self.end_draw(&rt)?;
        self.face_layer = Some(Layer {
            back,
            signature,
            origin_x,
            origin_y,
        });
        Ok(())
    }
    fn update_panel_layer(&mut self, st: &SceneState) -> Result<(), String> {
        let Some(qi) = st.expanded else {
            self.panel_layer = None;
            return Ok(());
        };
        let Some(quadrant) = st.cfg.quadrants.get(qi) else {
            self.panel_layer = None;
            return Ok(());
        };
        let layout = layout_panel(
            st.cfg,
            quadrant.items.len(),
            st.geom,
            st.screen_w,
            st.screen_h,
            qi,
        );
        let (origin_x, origin_y, width, height) = panel_layer_spec(&layout);
        let signature = panel_signature(st, qi, &layout, self.icon_epoch);
        let reuse = self.panel_layer.as_ref().is_some_and(|layer| {
            layer.signature == signature && layer.back.w == width && layer.back.h == height
        });
        if reuse {
            if let Some(layer) = self.panel_layer.as_mut() {
                layer.origin_x = origin_x;
                layer.origin_y = origin_y;
            }
            return Ok(());
        }
        let recycled = self
            .panel_layer
            .take()
            .filter(|layer| layer.back.w == width && layer.back.h == height);
        let back = if let Some(layer) = recycled {
            layer.back
        } else {
            Self::create_dib(width, height)?
        };
        let rt = self.bind_layer(&back, origin_x, origin_y)?;
        self.panel(&rt, st, qi, 1.0);
        if st.cfg.icon_style != IconStyle::Unified {
            self.draw_shell_icons(st, &rt);
        }
        self.end_draw(&rt)?;
        self.panel_layer = Some(Layer {
            back,
            signature,
            origin_x,
            origin_y,
        });
        Ok(())
    }

    fn draw_shell_icons(&mut self, st: &SceneState, rt: &ID2D1DCRenderTarget) {
        let Some(qi) = st.expanded else { return };
        let Some(q) = st.cfg.quadrants.get(qi) else {
            return;
        };
        let layout = layout_panel(st.cfg, q.items.len(), st.geom, st.screen_w, st.screen_h, qi);
        let (vx, vy, vw, vh) = layout.viewport();
        let visible: Vec<String> = q
            .items
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                let (_, y, _, h) = layout.item_cell(st.cfg, *i, st.scroll);
                y + h >= vy && y <= vy + vh
            })
            .map(|(_, item)| item.icon_source().to_owned())
            .collect();
        self.schedule_icon_paths(&visible);
        unsafe {
            rt.PushAxisAlignedClip(&rc(vx, vy, vw, vh), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        for (i, item) in q.items.iter().enumerate() {
            let bitmap = self.shell_bitmap(rt, item.icon_source(), st.cfg.icon_style, qi);
            let (x, y, w, h) = layout.item_cell(st.cfg, i, st.scroll);
            if y + h < vy || y > vy + vh {
                continue;
            }
            let Some(bitmap) = bitmap else {
                draw_icon(
                    rt,
                    self.b(WHITE, design::PRIMARY_A),
                    &item.kind,
                    x + w / 2.0,
                    y + 29.0,
                    15.0,
                    1.4,
                    self.stroke.as_ref(),
                );
                continue;
            };
            let rect = rc(x + w / 2.0 - 18.0, y + 11.0, 36.0, 36.0);
            unsafe {
                rt.DrawBitmap(
                    &bitmap,
                    Some(&rect),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
        unsafe { rt.PopAxisAlignedClip() };
    }

    pub fn warm_icons(&mut self, paths: &[String]) {
        self.schedule_icon_paths(paths);
    }

    fn schedule_icon_paths(&mut self, paths: &[String]) {
        // One extraction batch at a time; rapid scrolling must not spawn many COM threads.
        // Shell extraction stays off the UI thread: it can stall for a long time when
        // Explorer or a shell extension is busy.
        if !self.pending_shell_icons.is_empty() {
            return;
        }
        let mut jobs = Vec::new();
        for path in paths {
            if self.icon_pixels.contains_key(path) || !self.pending_shell_icons.insert(path.clone())
            {
                continue;
            }
            jobs.push(path.clone());
        }
        if jobs.is_empty() {
            return;
        }

        let tx = self.shell_icon_tx.clone();
        std::thread::spawn(move || {
            let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            for path in jobs {
                let pixels = load_image_pixels(&path).or_else(|| Renderer::load_shell_pixels(&path));
                if tx.send((path, pixels)).is_err() {
                    break;
                }
            }
            if com_initialized {
                unsafe { CoUninitialize() };
            }
        });
    }

    fn collect_icon_pixels(&mut self) {
        let ready: Vec<_> = self.shell_icon_rx.try_iter().collect();
        for (path, pixels) in ready {
            self.pending_shell_icons.remove(&path);
            if self.icon_pixels.contains_key(&path) {
                continue;
            }
            self.icon_pixels.insert(path, pixels);
            self.icon_epoch = self.icon_epoch.wrapping_add(1);
        }
    }

    fn shell_bitmap(
        &mut self,
        rt: &ID2D1DCRenderTarget,
        path: &str,
        style: IconStyle,
        qi: usize,
    ) -> Option<ID2D1Bitmap> {
        let key = (path.to_owned(), style, qi);
        if let Some(bitmap) = self.shell_icons.get(&key) {
            return bitmap.clone();
        }
        let Some(pixels) = self.icon_pixels.get(path).cloned() else {
            return None;
        };
        if self.shell_icons.len() >= 128 {
            self.shell_icons.clear();
        }
        let bitmap = pixels.and_then(|pixels| {
            let colored = if style == IconStyle::Tinted {
                tint_icon_pixels(&pixels, qi)
            } else {
                pixels
            };
            Self::create_shell_bitmap(rt, &colored)
        });
        self.shell_icons.insert(key, bitmap.clone());
        bitmap
    }

    fn load_shell_pixels(path: &str) -> Option<Vec<u8>> {
        const SIZE: i32 = 36;
        let (source, icon_index) = if path.to_ascii_lowercase().ends_with(".lnk") {
            resolve_shortcut_icon_source(path).unwrap_or_else(|| (path.to_owned(), 0))
        } else {
            (path.to_owned(), 0)
        };
        let icon_index = icon_index.max(0);
        let source = resolve_system_icon_path(&source);
        let target = crate::sys::wide(&source);
        let mut info = SHFILEINFOW::default();
        // Read executable resources directly: avoid third-party Shell extensions for
        // the common .exe/.dll case. Other file types retain their Windows association.
        let direct = std::path::Path::new(&source)
            .extension()
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("exe")
                    || ext.eq_ignore_ascii_case("dll")
                    || ext.eq_ignore_ascii_case("ico")
            });
        let extracted = direct
            && unsafe {
                ExtractIconExW(
                    PCWSTR(target.as_ptr()),
                    icon_index,
                    Some(&mut info.hIcon),
                    None,
                    1,
                )
            } > 0
            && !info.hIcon.is_invalid();
        let result = if extracted {
            1
        } else {
            unsafe {
                SHGetFileInfoW(
                    PCWSTR(target.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut info),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                )
            }
        };
        if result == 0 || info.hIcon.is_invalid() {
            return None;
        }

        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(info.hIcon);
            }
            return None;
        }
        let bitmap_info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib =
            unsafe { CreateDIBSection(Some(dc), &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0) };
        let Ok(dib) = dib else {
            unsafe {
                let _ = DeleteDC(dc);
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(info.hIcon);
            }
            return None;
        };
        let old = unsafe { SelectObject(dc, HGDIOBJ(dib.0)) };
        unsafe {
            std::ptr::write_bytes(bits as *mut u8, 0, (SIZE * SIZE * 4) as usize);
        }
        let _ = unsafe { DrawIconEx(dc, 0, 0, info.hIcon, SIZE, SIZE, 0, None, DI_NORMAL) };

        let pixels =
            unsafe { std::slice::from_raw_parts(bits as *const u8, (SIZE * SIZE * 4) as usize) };
        let pixels = pixels.to_vec();
        unsafe {
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(dc);
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(info.hIcon);
        }
        pixels
            .chunks_exact(4)
            .any(|pixel| pixel[3] > 0)
            .then_some(pixels)
    }

    fn create_shell_bitmap(rt: &ID2D1DCRenderTarget, pixels: &[u8]) -> Option<ID2D1Bitmap> {
        const SIZE: i32 = 36;
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: SIZE as u32,
            height: SIZE as u32,
        };
        unsafe {
            rt.CreateBitmap(
                size,
                Some(pixels.as_ptr() as *const _),
                (SIZE * 4) as u32,
                &properties,
            )
            .ok()
        }
    }

    fn realize_category_bitmaps(&mut self, st: &SceneState, rt: &ID2D1DCRenderTarget) {
        let wanted: Vec<String> = st
            .cfg
            .quadrants
            .iter()
            .filter_map(|quadrant| crate::icons::custom_icon_path(&quadrant.category_icon))
            .map(str::to_string)
            .collect();
        self.category_bitmaps
            .retain(|path, _| wanted.iter().any(|wanted| wanted == path));
        let mut missing = Vec::new();
        for path in wanted {
            if self.category_bitmaps.contains_key(&path) {
                continue;
            }
            if let Some(pixels) = self.icon_pixels.get(&path).cloned() {
                let bitmap = pixels.and_then(|pixels| Self::create_shell_bitmap(rt, &pixels));
                self.category_bitmaps.insert(path, bitmap);
            } else {
                missing.push(path);
            }
        }
        self.schedule_icon_paths(&missing);
    }

    fn ring(&self, rt: &ID2D1DCRenderTarget, st: &SceneState) {
        let g = st.geom;
        let opacity = st.cfg.opacity.clamp(0.3, 1.0);
        // Soft shadows remain transparent, with no framebuffer/wallpaper sampling.
        for (r, a) in [(g.r_disc() + 7.0, 0.035), (g.r_disc() + 4.0, 0.055)] {
            for q in 0..g.n {
                let center = g.center_angle(q);
                let half = 180.0 / g.n as f32;
                self.arc(
                    rt,
                    g,
                    r - g.stroke / 2.0,
                    (center - half + ARC_GAP_DEG).to_radians(),
                    (center + half - ARC_GAP_DEG).to_radians(),
                    g.stroke,
                    (0.0, 0.0, 0.0),
                    a,
                );
            }
        }
        for q in 0..g.n {
            let center = g.center_angle(q);
            let half = 180.0 / g.n as f32;
            let a0 = (center - half + ARC_GAP_DEG).to_radians();
            let a1 = (center + half - ARC_GAP_DEG).to_radians();
            let hot = st.hover == Hit::Quadrant(q);
            let active = st.expanded == Some(q);
            let drop_target = st.dragging_item && hot && !active;
            let col = ACCENT;
            self.arc(
                rt,
                g,
                g.r_mid,
                a0,
                a1,
                g.stroke,
                INK,
                (0.76 + if hot { 0.08 } else { 0.0 }) * opacity,
            );
            if hot || active {
                self.arc(
                    rt,
                    g,
                    g.r_mid,
                    a0,
                    a1,
                    g.stroke - 2.0,
                    WHITE,
                    if drop_target {
                        0.28
                    } else if active {
                        design::CARD_A
                    } else {
                        design::HOVER_A
                    },
                );
            }
            self.arc(rt, g, g.r_disc() - 0.6, a0, a1, 0.8, WHITE, 0.16);
            self.arc(
                rt,
                g,
                g.r_mid - g.stroke / 2.0 + 0.6,
                a0,
                a1,
                0.7,
                WHITE,
                0.09,
            );
            self.arc(
                rt,
                g,
                g.r_disc() - 5.0,
                (center - half + 9.0).to_radians(),
                (center + half - 9.0).to_radians(),
                if active || hot { 2.0 } else { 1.2 },
                if active || hot { col } else { WHITE },
                if active || hot { 0.95 } else { design::WEAK_A },
            );
            if let Some(quad) = st.cfg.quadrants.get(q) {
                let a = center.to_radians();
                let x = g.cx + g.r_mid * a.cos();
                let y = g.cy + g.r_mid * a.sin();
                let icon_kind = match quad.category_icon.as_str() {
                    "" | "auto" => crate::icons::category_icon(&quad.label).unwrap_or(&quad.kind),
                    kind if crate::icons::is_builtin_icon(kind) => kind,
                    _ => crate::icons::category_icon(&quad.label).unwrap_or(&quad.kind),
                };
                let custom = crate::icons::custom_icon_path(&quad.category_icon).and_then(|path| {
                    self.category_bitmaps
                        .get(path)
                        .and_then(|bitmap| bitmap.as_ref())
                });
                let color = if hot || active { col } else { WHITE };
                match st.cfg.category_display_mode {
                    CategoryDisplayMode::Icon => {
                        if let Some(bitmap) = custom {
                            draw_category_bitmap(rt, bitmap, x, y, 22.0, 0.96);
                        } else {
                            draw_icon(
                                rt,
                                self.b(color, 0.96),
                                icon_kind,
                                x,
                                y,
                                18.0,
                                1.6,
                                self.stroke.as_ref(),
                            );
                        }
                    }
                    CategoryDisplayMode::Text => self.curved_category_text(
                        rt,
                        &quad.label,
                        g,
                        center,
                        if hot || active { col } else { WHITE },
                    ),
                    CategoryDisplayMode::Both => {
                        if let Some(bitmap) = custom {
                            draw_category_bitmap(rt, bitmap, x, y - 6.0, 18.0, 0.94);
                        } else {
                            draw_icon(
                                rt,
                                self.b(color, 0.94),
                                icon_kind,
                                x,
                                y - 6.0,
                                16.0,
                                1.5,
                                self.stroke.as_ref(),
                            );
                        }
                        self.text_glass(
                            rt,
                            &quad.label,
                            rc(x - 35.0, y + 9.0, 70.0, 16.0),
                            self.small.as_ref().unwrap(),
                            if hot || active { col } else { WHITE },
                            if hot || active {
                                design::PRIMARY_A
                            } else {
                                design::SECONDARY_A
                            },
                        );
                    }
                }
            }
        }
    }
    fn face(&self, rt: &ID2D1DCRenderTarget, st: &SceneState) {
        self.environment_background(rt, st);
        let g = st.geom;
        let opacity = st.cfg.opacity.clamp(0.3, 1.0);
        let r = g.r_chip();
        self.ellipse(rt, g.cx, g.cy + 4.0, r + 3.0, (0.0, 0.0, 0.0), 0.075);
        self.ellipse(rt, g.cx, g.cy, r, INK, 0.68 * opacity);
        unsafe {
            rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: p(g.cx, g.cy),
                    radiusX: r - 0.5,
                    radiusY: r - 0.5,
                },
                self.b(WHITE, 0.15),
                0.8,
                None,
            );
        }
        let cpu_color = (0.28, 0.86, 0.91);
        let memory_color = (0.72, 0.58, 1.0);
        self.progress_ring(rt, g, r - 6.0, st.resources.cpu, cpu_color);
        self.progress_ring(rt, g, r - 12.0, st.resources.memory, memory_color);
        self.text_glass(
            rt,
            &st.cfg.clock_text(),
            rc(g.cx - r + 3.0, g.cy - 27.0, 2.0 * r - 6.0, 48.0),
            if st.cfg.clock_text().len() > 5 {
                self.clock_compact.as_ref().unwrap()
            } else {
                self.clock.as_ref().unwrap()
            },
            WHITE,
            design::PRIMARY_A,
        );
    }
    fn environment_background(&self, rt: &ID2D1DCRenderTarget, st: &SceneState) {
        let g = st.geom;
        // The light sector follows the 24-hour dial: midnight at 6 o'clock,
        // noon at 12 o'clock, and time advances clockwise.
        let radius = (g.r_chip() - 2.0).max(1.0);
        let minute = st.local_time_seconds / 60.0;
        let daylight = st
            .environment
            .map_or((360.0..1080.0).contains(&minute), |weather| {
                weather
                    .sunrise_minute
                    .zip(weather.sunset_minute)
                    .map(|(sunrise, sunset)| minute >= sunrise as f32 && minute < sunset as f32)
                    .unwrap_or(weather.is_day)
            });
        self.ellipse(rt, g.cx, g.cy, radius, (0.055, 0.10, 0.23), 0.74);
        let (sunrise, sunset) = st
            .environment
            .and_then(|weather| weather.sunrise_minute.zip(weather.sunset_minute))
            .unwrap_or((360, 1080));
        let angle_for_minute =
            |minute: f32| minute / 1440.0 * std::f32::consts::TAU + std::f32::consts::FRAC_PI_2;
        self.day_sector(
            rt,
            g,
            radius,
            angle_for_minute(sunrise as f32),
            angle_for_minute(sunset as f32),
        );

        // Frozen pose. The picture is replaced only when a new weather snapshot arrives.
        let phase = 0.0;
        if let Some(weather) = st.environment {
            self.weather_illustration(
                rt,
                g,
                radius,
                weather.weather_code,
                weather.cloud_cover,
                weather.wind_speed_kmh,
                weather.wind_direction,
                phase,
                daylight,
            );
        } else {
            self.weather_illustration(rt, g, radius, 0, 0.0, 0.0, 0.0, phase, daylight);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn weather_illustration(
        &self,
        rt: &ID2D1DCRenderTarget,
        g: &RingGeom,
        radius: f32,
        code: i32,
        cloud_cover: f32,
        wind_speed_kmh: f32,
        wind_direction: f32,
        phase: f32,
        daylight: bool,
    ) {
        let partly_cloudy = code == 2 || (cloud_cover > 60.0 && code <= 1);
        let overcast = matches!(code, 3 | 45 | 48);
        let celestial = matches!(code, 0..=2);
        let rain = matches!(code, 51..=67 | 80..=82 | 95..=99);
        let snow = matches!(code, 71..=77 | 85 | 86);
        let hail = matches!(code, 96 | 99);
        let thunder = matches!(code, 95..=99);
        let fog = matches!(code, 45 | 48);
        let tau = std::f32::consts::TAU;
        let drift = (phase * 0.16).sin() * radius * 0.055;
        let icon_x = g.cx - radius * 0.12;
        let icon_y = g.cy - radius * 0.31;
        let sun = (1.0, 0.84, 0.42);
        let moon = (0.79, 0.87, 1.0);
        let night_sky = (0.055, 0.10, 0.23);

        // Clear weather gets a sun by day and a crescent moon at night. Partly cloudy
        // conditions keep the same sky object and let the animated cloud pass in front.
        if celestial && !overcast {
            if daylight {
                let pulse = (phase * 1.7).sin() * radius * 0.006;
                for ray in 0..8 {
                    let angle = ray as f32 * tau / 8.0 + phase * 0.12;
                    let inner = radius * 0.105;
                    let outer = radius * 0.155 + pulse;
                    unsafe {
                        rt.DrawLine(
                            p(icon_x + inner * angle.cos(), icon_y + inner * angle.sin()),
                            p(icon_x + outer * angle.cos(), icon_y + outer * angle.sin()),
                            self.b(sun, 0.66),
                            1.5,
                            self.stroke.as_ref(),
                        );
                    }
                }
                self.ellipse(rt, icon_x, icon_y, radius * 0.105 + pulse * 0.2, sun, 0.95);
            } else {
                self.ellipse(rt, icon_x, icon_y, radius * 0.115, moon, 0.95);
                self.ellipse(
                    rt,
                    icon_x + radius * 0.055,
                    icon_y - radius * 0.035,
                    radius * 0.108,
                    night_sky,
                    0.97,
                );
            }
        }

        let cloud_present =
            partly_cloudy || overcast || rain || snow || hail || fog || (code != 0 && code != 1);
        let cloud_x = g.cx + radius * 0.13 + drift;
        let cloud_y = g.cy - radius * 0.27;
        let cloud_color = if daylight {
            (0.83, 0.91, 0.98)
        } else {
            (0.57, 0.68, 0.84)
        };
        if cloud_present {
            let cloud_alpha = if partly_cloudy {
                0.73
            } else if overcast {
                0.86
            } else {
                0.82
            };
            self.ellipse_xy(
                rt,
                cloud_x - radius * 0.15,
                cloud_y + radius * 0.025,
                radius * 0.145,
                radius * 0.09,
                cloud_color,
                cloud_alpha,
            );
            self.ellipse_xy(
                rt,
                cloud_x,
                cloud_y - radius * 0.035,
                radius * 0.17,
                radius * 0.13,
                cloud_color,
                cloud_alpha,
            );
            self.ellipse_xy(
                rt,
                cloud_x + radius * 0.15,
                cloud_y + radius * 0.02,
                radius * 0.13,
                radius * 0.085,
                cloud_color,
                cloud_alpha,
            );
            self.ellipse_xy(
                rt,
                cloud_x,
                cloud_y + radius * 0.075,
                radius * 0.26,
                radius * 0.075,
                cloud_color,
                cloud_alpha,
            );
        }

        // Wind direction is where the wind comes from; particles travel the opposite way.
        if wind_speed_kmh >= 20.0 {
            let flow = (wind_direction + 180.0).to_radians();
            let speed = ((wind_speed_kmh / 55.0).sqrt()).clamp(0.65, 2.2);
            let vx = flow.cos();
            let vy = flow.sin();
            for i in 0..5 {
                let lane = i as f32 - 2.0;
                let along = (phase * (0.42 + speed * 0.24) + i as f32 * 0.23).rem_euclid(1.0);
                let x = cloud_x + (along - 0.5) * radius * 0.58 + lane * radius * 0.025;
                let y = g.cy - radius * (0.06 + i as f32 * 0.045);
                let length = radius * (0.06 + speed * 0.025);
                unsafe {
                    rt.DrawLine(
                        p(x, y),
                        p(x + vx * length, y + vy * length),
                        self.b((0.77, 0.87, 0.96), (0.22 + speed * 0.12).min(0.55)),
                        1.1,
                        self.stroke.as_ref(),
                    );
                }
            }
        }

        if rain || snow || hail {
            for i in 0..7 {
                let x = cloud_x + (i as f32 - 3.0) * radius * 0.075;
                let rate = if snow {
                    0.48
                } else if hail {
                    1.15
                } else {
                    1.35
                };
                let fall = (phase * rate + i as f32 * 0.37).rem_euclid(1.0);
                let y = cloud_y + radius * (0.15 + fall * 0.38);
                if hail {
                    let wobble = (phase * 3.0 + i as f32).sin() * 2.3;
                    self.ellipse(rt, x + wobble, y, 2.2, (0.82, 0.94, 1.0), 0.95);
                    self.ellipse(rt, x + wobble - 0.5, y - 0.5, 0.7, WHITE, 0.8);
                } else if snow {
                    let wobble = (phase * 1.6 + i as f32).sin() * 3.0;
                    self.ellipse(rt, x + wobble, y, 1.8, WHITE, 0.9);
                } else {
                    let slant = if wind_speed_kmh >= 20.0 {
                        -2.0 - wind_speed_kmh.min(90.0) * 0.045
                    } else {
                        -2.0
                    };
                    unsafe {
                        rt.DrawLine(
                            p(x, y),
                            p(x + slant, y + radius * 0.075),
                            self.b((0.62, 0.83, 1.0), 0.92),
                            1.6,
                            self.stroke.as_ref(),
                        );
                    }
                }
            }
        }

        if fog {
            for line in 0..3 {
                let y = cloud_y + radius * (0.14 + line as f32 * 0.07);
                let dx = (phase * 0.22 + line as f32).sin() * radius * 0.05;
                unsafe {
                    rt.DrawLine(
                        p(cloud_x - radius * 0.26 + dx, y),
                        p(cloud_x + radius * 0.26 + dx, y),
                        self.b(WHITE, 0.72),
                        2.0,
                        self.stroke.as_ref(),
                    );
                }
            }
        }

        if thunder {
            // Brief periodic flashes keep lightning visibly animated without a random source.
            let flash = (phase * 2.6).sin() > 0.94;
            if flash {
                self.ellipse_xy(
                    rt,
                    g.cx,
                    g.cy - radius * 0.24,
                    radius * 0.43,
                    radius * 0.31,
                    (0.62, 0.76, 1.0),
                    0.17,
                );
            }
            let bolt_x = cloud_x + radius * 0.07;
            let bolt_y = cloud_y + radius * 0.11;
            let bolt = [
                p(bolt_x + 3.0, bolt_y),
                p(bolt_x - 4.0, bolt_y + radius * 0.14),
                p(bolt_x + 1.0, bolt_y + radius * 0.14),
                p(bolt_x - 5.0, bolt_y + radius * 0.29),
            ];
            let alpha = if flash { 1.0 } else { 0.84 };
            for pair in bolt.windows(2) {
                unsafe {
                    rt.DrawLine(
                        pair[0],
                        pair[1],
                        self.b((0.95, 0.88, 0.50), alpha),
                        2.4,
                        None,
                    );
                }
            }
        }

        if wind_speed_kmh >= 118.0 {
            // Hurricane-force winds (118 km/h and above) get a rotating typhoon spiral.
            let cx = g.cx + radius * 0.27;
            let cy = g.cy - radius * 0.24;
            let turns = 1.45;
            let steps = 36;
            let mut previous = None;
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let angle = phase * 1.8 + t * turns * tau;
                let spiral_radius = radius * (0.018 + t * 0.19);
                let point = p(
                    cx + spiral_radius * angle.cos(),
                    cy + spiral_radius * angle.sin(),
                );
                if let Some(from) = previous {
                    unsafe {
                        rt.DrawLine(
                            from,
                            point,
                            self.b((0.70, 0.88, 1.0), 0.94),
                            1.8,
                            self.stroke.as_ref(),
                        );
                    }
                }
                previous = Some(point);
            }
            self.ellipse(rt, cx, cy, radius * 0.025, WHITE, 0.95);
        }

        // Keep an animated cloud for any non-clear WMO condition not explicitly handled above.
        if !celestial && !cloud_present {
            self.ellipse_xy(
                rt,
                g.cx + drift,
                g.cy - radius * 0.23,
                radius * 0.22,
                radius * 0.10,
                WHITE,
                0.52,
            );
        }
    }
    fn progress_ring(
        &self,
        rt: &ID2D1DCRenderTarget,
        g: &RingGeom,
        radius: f32,
        value: f32,
        color: (f32, f32, f32),
    ) {
        let start = -std::f32::consts::FRAC_PI_2;
        let middle = start + std::f32::consts::PI;
        let end = start + std::f32::consts::TAU;
        self.arc(rt, g, radius, start, middle, 2.2, WHITE, design::DIVIDER_A);
        self.arc(rt, g, radius, middle, end, 2.2, WHITE, design::DIVIDER_A);

        let progress_end = start + std::f32::consts::TAU * value.clamp(0.0, 99.5) / 100.0;
        if progress_end > start {
            let first_end = progress_end.min(middle);
            self.arc(rt, g, radius, start, first_end, 2.2, color, 0.95);
            if progress_end > middle {
                self.arc(rt, g, radius, middle, progress_end, 2.2, color, 0.95);
            }
        }
    }
    fn panel(&self, rt: &ID2D1DCRenderTarget, st: &SceneState, qi: usize, alpha: f32) {
        let Some(q) = st.cfg.quadrants.get(qi) else {
            return;
        };
        let l = layout_panel(st.cfg, q.items.len(), st.geom, st.screen_w, st.screen_h, qi);
        let a = alpha;
        let col = ACCENT;
        self.round(
            rt,
            rc(l.x - 3.0, l.y + 5.0, l.w + 6.0, l.h + 3.0),
            design::PANEL_RADIUS,
            (0.0, 0.0, 0.0),
            0.12 * a,
        );
        self.round(
            rt,
            rc(l.x, l.y, l.w, l.h),
            design::PANEL_RADIUS,
            INK,
            (design::GLASS_PANEL_A + if st.drop_hot { 0.06 } else { 0.0 }) * a,
        );
        self.outline(
            rt,
            rc(l.x, l.y, l.w, l.h),
            design::PANEL_RADIUS,
            if st.drop_hot { col } else { WHITE },
            if st.drop_hot {
                0.85 * a
            } else {
                design::DIVIDER_A * a
            },
        );
        let pad = st.cfg.panel_padding;
        self.round(
            rt,
            rc(l.x + pad, l.y + 18.0, 3.0, 20.0),
            1.5,
            col,
            a,
        );
        let (ex, ey, ew, eh) = design::edit_box(l.w);
        self.text_glass(
            rt,
            &q.label,
            rc(
                l.x + pad + 12.0,
                l.y + ey,
                (ex - pad - 20.0).max(40.0),
                eh,
            ),
            self.heading.as_ref().unwrap(),
            WHITE,
            design::PRIMARY_A * a,
        );
        let editing = st.hover == Hit::PanelEdit;
        self.round(
            rt,
            rc(l.x + ex, l.y + ey, ew, eh),
            design::capsule_radius(eh),
            if st.edit_mode { col } else { WHITE },
            if st.edit_mode {
                a
            } else if editing {
                design::HOVER_A * a
            } else {
                design::CARD_A * a
            },
        );
        self.text_glass(
            rt,
            if st.edit_mode { "完成" } else { "整理" },
            rc(l.x + ex, l.y + ey, ew, eh),
            self.small.as_ref().unwrap(),
            WHITE,
            if st.edit_mode {
                design::PRIMARY_A * a
            } else {
                design::SECONDARY_A * a
            },
        );
        let (cx, cy, cw, ch) = design::close_box(l.w);
        let close = st.hover == Hit::PanelClose;
        self.round(
            rt,
            rc(l.x + cx, l.y + cy, cw, ch),
            design::capsule_radius(ch),
            WHITE,
            if close {
                design::HOVER_A * a
            } else {
                design::CARD_A * a
            },
        );
        unsafe {
            let x = l.x + cx + cw / 2.0;
            let y = l.y + cy + ch / 2.0;
            for (s, t) in [(-4.0, 4.0), (4.0, -4.0)] {
                rt.DrawLine(
                    p(x - 4.0, y + s),
                    p(x + 4.0, y + t),
                    self.b(
                        WHITE,
                        if close {
                            design::PRIMARY_A * a
                        } else {
                            design::SECONDARY_A * a
                        },
                    ),
                    1.2,
                    self.stroke.as_ref(),
                );
            }
        }
        let (vx, vy, vw, vh) = l.viewport();
        unsafe {
            rt.PushAxisAlignedClip(&rc(vx, vy, vw, vh), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        if q.items.is_empty() {
            self.text_glass(
                rt,
                "拖入文件，开启你的收藏",
                rc(vx, vy, vw, vh),
                self.name.as_ref().unwrap(),
                WHITE,
                design::SECONDARY_A * a,
            );
        }
        for (i, it) in q.items.iter().enumerate() {
            let (x, y, w, h) = l.item_cell(st.cfg, i, st.scroll);
            if y + h < vy || y > vy + vh {
                continue;
            }
            let hot = st.hover == Hit::Item { qi, index: i };
            let del = st.hover == Hit::ItemDelete { qi, index: i };
            let plate = design::PLATE_RADIUS;
            self.round(
                rt,
                rc(x, y, w, h - 4.0),
                plate,
                WHITE,
                (if hot { design::HOVER_A } else { design::CARD_A }) * a,
            );
            self.round(
                rt,
                rc(x + w / 2.0 - 23.0, y + 7.0, 46.0, 43.0),
                design::concentric(plate, 8.0),
                WHITE,
                design::CARD_A * a,
            );
            if st.cfg.icon_style == IconStyle::Unified {
                draw_icon(
                    rt,
                    self.b(if hot { col } else { WHITE }, design::PRIMARY_A * a),
                    &it.kind,
                    x + w / 2.0,
                    y + 29.0,
                    15.0,
                    1.4,
                    self.stroke.as_ref(),
                );
            }
            let mut name = it.name.clone();
            if name.chars().count() > 10 {
                name = name.chars().take(9).collect::<String>() + "…";
            }
            self.text_glass(
                rt,
                &name,
                rc(x + 4.0, y + st.cfg.icon_size + 8.0, w - 8.0, 22.0),
                self.name.as_ref().unwrap(),
                WHITE,
                design::PRIMARY_A * a,
            );
            if st.edit_mode {
                let bx = x + w - 6.0;
                let by = y + 7.0;
                self.ellipse(
                    rt,
                    bx,
                    by,
                    9.0,
                    design::WARNING,
                    if del { a } else { 0.92 * a },
                );
                unsafe {
                    rt.DrawLine(
                        p(bx - 3.0, by),
                        p(bx + 3.0, by),
                        self.b(WHITE, a),
                        1.3,
                        self.stroke.as_ref(),
                    );
                }
            }
        }
        unsafe {
            rt.PopAxisAlignedClip();
        }
        if l.scroll_max > 0.0 {
            let track = vh - 12.0;
            let thumb = (track * vh / l.content_h).max(20.0);
            let y = vy + 6.0 + (track - thumb) * st.scroll / l.scroll_max;
            self.round(
                rt,
                rc(l.x + l.w - 8.0, y, 1.0, thumb),
                0.5,
                WHITE,
                design::WEAK_A * a,
            );
        }
        let footer = if let Some(status) = st.status {
            status.to_string()
        } else if st.dragging_item && matches!(st.hover, Hit::Quadrant(q) if st.expanded != Some(q))
        {
            "松开鼠标 · 移到这个分类".into()
        } else if st.drop_hot {
            "松开鼠标 · 收纳到此分类".into()
        } else if st.edit_mode {
            "拖到其他分类 · 拖动排序 · 点 − 删除".into()
        } else {
            format!("{} 个收藏 · 中键拖动位置", q.items.len())
        };
        self.text_glass(
            rt,
            &footer,
            rc(
                l.x + design::GAP_M,
                l.y + l.h - PANEL_FOOTER,
                l.w - design::GAP_M * 2.0,
                PANEL_FOOTER,
            ),
            self.small.as_ref().unwrap(),
            if st.drop_hot { col } else { WHITE },
            if st.drop_hot {
                design::PRIMARY_A * a
            } else {
                design::SECONDARY_A * a
            },
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn scene<'a>(cfg: &'a Config, geom: &'a RingGeom) -> SceneState<'a> {
        SceneState {
            cfg,
            geom,
            screen_w: 1000.0,
            screen_h: 800.0,
            expanded: Some(0),
            scroll: 0.0,
            edit_mode: false,
            dragging_item: false,
            hover: Hit::None,
            panel_alpha: 1.0,
            panel_scale: 1.0,
            drop_hot: false,
            status: None,
            resources: crate::sys::ResourceUsage {
                cpu: 12.0,
                memory: 40.0,
            },
            second_phase: 12.0,
            local_time_seconds: 40_000.0,
            environment: None,
        }
    }
    #[test]
    fn layer_cache_ignores_fade_and_dock_position() {
        let cfg = Config::default();
        let icons = HashMap::new();
        let geom_a = geom();
        let mut geom_b = geom();
        geom_b.cx += 48.0;
        geom_b.cy -= 36.0;
        let mut state = scene(&cfg, &geom_a);
        let moved = scene(&cfg, &geom_b);
        assert_eq!(shell_signature(&state, &icons), shell_signature(&moved, &icons));
        assert_eq!(face_signature(&state), face_signature(&moved));
        state.panel_alpha = 0.2;
        state.second_phase = 12.2;
        assert_eq!(shell_signature(&state, &icons), shell_signature(&moved, &icons));
        assert_eq!(face_signature(&state), face_signature(&moved));
        assert_ne!(second_hand_origin(&state), second_hand_origin(&moved));
        let shell_before = shell_signature(&state, &icons);
        let face_before = face_signature(&state);
        state.resources.cpu = 80.0;
        assert_eq!(shell_signature(&state, &icons), shell_before);
        assert_ne!(face_signature(&state), face_before);
        state.resources.cpu = 12.0;
        state.hover = Hit::Quadrant(1);
        assert_ne!(shell_signature(&state, &icons), shell_before);
        assert_eq!(face_signature(&state), face_before);
        state.hover = Hit::None;
        state.second_phase = 12.0;
        let layout = layout_panel(
            &cfg,
            cfg.quadrants[0].items.len(),
            &geom_a,
            1000.0,
            800.0,
            0,
        );
        let base = panel_signature(&state, 0, &layout, 2);
        state.panel_alpha = 0.35;
        state.resources.cpu = 80.0;
        assert_eq!(panel_signature(&state, 0, &layout, 2), base);
        state.hover = Hit::Quadrant(1);
        assert_eq!(panel_signature(&state, 0, &layout, 2), base);
        state.hover = Hit::Item { qi: 0, index: 0 };
        assert_ne!(panel_signature(&state, 0, &layout, 2), base);
        state.hover = Hit::None;
        state.scroll = 24.0;
        assert_ne!(panel_signature(&state, 0, &layout, 2), base);
    }
    #[test]
    fn built_in_shortcuts_have_visible_shell_icons() {
        for target in ["notepad.exe", "calc.exe", "explorer.exe", "ms-screenclip:"] {
            let pixels = Renderer::load_shell_pixels(target)
                .unwrap_or_else(|| panic!("No visible system icon for {target}"));
            assert!(pixels.chunks_exact(4).any(|pixel| pixel[3] > 0));
        }
    }
    fn geom() -> RingGeom {
        RingGeom {
            cx: 500.0,
            cy: 320.0,
            r_mid: 136.0,
            stroke: 44.0,
            n: 4,
        }
    }
    #[test]
    fn moved_dock_panels_fit_and_bottom_uses_above() {
        let cfg = Config::default();
        let mut g = geom();
        for (x, y) in [
            (170.0, 170.0),
            (830.0, 170.0),
            (170.0, 630.0),
            (830.0, 630.0),
        ] {
            g.cx = x;
            g.cy = y;
            let l = layout_panel(&cfg, 61, &g, 1000.0, 800.0, 0);
            assert!(l.x >= 12.0 && l.y >= 12.0 && l.x + l.w <= 988.0 && l.y + l.h <= 788.0);
            if y == 630.0 {
                assert!(l.y + l.h < g.cy - g.r_disc());
            }
        }
    }

    #[test]
    fn compact_screens_and_large_icons_have_valid_layout() {
        let cfg = Config {
            icon_size: 96.0,
            panel_padding: 64.0,
            item_gap: 64.0,
            ..Config::default()
        };
        for (w, h) in [(320.0, 480.0), (640.0, 480.0), (1280.0, 720.0)] {
            let mut g = geom();
            g.cx = w / 2.0;
            g.cy = h * 0.4;
            let l = layout_panel(&cfg, 80, &g, w, h, 0);
            assert!(l.x >= 0.0 && l.y >= 0.0 && l.x + l.w <= w && l.y + l.h <= h);
            assert!(l.scroll_max.is_finite() && l.cols >= 1);
            let (_, y, _, ch) = l.item_cell(&cfg, 79, l.scroll_max);
            let (_, vy, _, vh) = l.viewport();
            assert!(y + ch <= vy + vh + 0.1);
        }
    }

    #[test]
    fn panel_stays_on_screen() {
        for n in [0, 1, 8, 100] {
            for q in 0..8 {
                let l = layout_panel(&Config::default(), n, &geom(), 1000.0, 800.0, q);
                assert!(l.x >= 0.0 && l.y >= 0.0 && l.x + l.w <= 1000.0 && l.y + l.h <= 800.0);
                assert!(l.cols > 0);
            }
        }
    }
    #[test]
    fn scroll_last_row_reachable() {
        let cfg = Config::default();
        let l = layout_panel(&cfg, 70, &geom(), 1000.0, 800.0, 0);
        let (_, y, _, h) = l.item_cell(&cfg, 69, l.scroll_max);
        let (_, vy, _, vh) = l.viewport();
        assert!(y + h <= vy + vh + 0.1);
    }
    #[test]
    fn corner_is_not_interactive() {
        assert!(!rounded_contains(1.0, 1.0, 0.0, 0.0, 100.0, 100.0, 20.0));
        assert!(rounded_contains(20.0, 20.0, 0.0, 0.0, 100.0, 100.0, 20.0));
    }
}
