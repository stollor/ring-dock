//! 托盘和圆环的菜单。系统菜单换成和面板同一套玻璃：外圆角 24，行高 40。
use crate::sys::wide;
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    FillRect, GetStockObject, GetTextExtentPoint32W, RoundRect, ScreenToClient, SelectObject,
    SetBkMode, SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HDC, HFONT, NULL_BRUSH, NULL_PEN,
    OUT_DEFAULT_PRECIS, PS_SOLID,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, LoadCursorW, PostQuitMessage, RegisterClassW, SetForegroundWindow, SetWindowPos,
    ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MSG,
    SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_ACTIVATE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

const ROW: i32 = 40;
const GAP: i32 = 4;
const PAD: i32 = 8;
const PAGE: COLORREF = COLORREF(0x001E1C1C);
const INK: COLORREF = COLORREF(0x00F5F5F5);
const MUTED: COLORREF = COLORREF(0x007A7A7A);
const HOVER: COLORREF = COLORREF(0x004A4949);
const LINE: COLORREF = COLORREF(0x00525252);
const CLASS_NAME: &str = "RingDockMenu";

pub struct Entry {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
}

struct Session {
    entries: Vec<Entry>,
    rects: Vec<RECT>,
    hover: isize,
    result: u32,
    done: bool,
    font: isize,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static CLASS_READY: Mutex<bool> = Mutex::new(false);

pub fn show(entries: Vec<Entry>) -> u32 {
    if entries.is_empty() {
        return 0;
    }
    let font = menu_font();
    let width = menu_width(&entries, font);
    let rects = layout(&entries, width);
    let height = rects
        .last()
        .map(|rect| rect.bottom + PAD)
        .unwrap_or(PAD * 2);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let (x, y) = place(cursor, width, height);
    {
        let mut session = SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *session = Some(Session {
            entries,
            rects,
            hover: -1,
            result: 0,
            done: false,
            font: font.0 as isize,
        });
    }
    register_class();
    let class = wide(CLASS_NAME);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(deskpin::module_handle()),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        let _ = SESSION.lock().map(|mut session| session.take());
        unsafe {
            let _ = DeleteObject(HFONT(font.0 as *mut _).into());
        }
        return 0;
    };
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, 48, 48);
        let _ = SetWindowRgn(hwnd, Some(region), false);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
        SetCapture(hwnd);
    }
    loop {
        let finished = SESSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_none_or(|session| session.done);
        if finished {
            break;
        }
        let mut message = MSG::default();
        let status = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if status.0 == 0 {
            unsafe { PostQuitMessage(message.wParam.0 as i32) };
            break;
        }
        if status.0 < 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    let result = SESSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|session| session.result)
        .unwrap_or(0);
    unsafe {
        if !hwnd.0.is_null() && windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool()
        {
            let _ = DestroyWindow(hwnd);
        }
        let _ = ReleaseCapture();
    }
    if let Some(session) = SESSION.lock().ok().and_then(|mut session| session.take()) {
        unsafe {
            let _ = DeleteObject(HFONT(session.font as *mut _).into());
        }
        return session.result;
    }
    result
}

fn menu_font() -> HFONT {
    let face = wide("Segoe UI Variable Text");
    unsafe {
        CreateFontW(
            -15,
            0,
            0,
            0,
            500,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn menu_width(entries: &[Entry], font: HFONT) -> i32 {
    let screen = unsafe { windows::Win32::Graphics::Gdi::GetDC(None) };
    let previous = unsafe { SelectObject(screen, font.into()) };
    let mut width = 220;
    for entry in entries {
        if entry.label.is_empty() {
            continue;
        }
        let text = wide(&entry.label);
        let mut size = windows::Win32::Foundation::SIZE::default();
        unsafe {
            let _ = GetTextExtentPoint32W(screen, &text[..text.len() - 1], &mut size);
        }
        width = width.max(size.cx + 48);
    }
    unsafe {
        SelectObject(screen, previous);
        windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
    }
    width.min(360)
}

fn layout(entries: &[Entry], width: i32) -> Vec<RECT> {
    let mut y = PAD;
    let mut rects = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            y += GAP;
        }
        if entry.label.is_empty() {
            rects.push(RECT {
                left: PAD + 8,
                top: y + 4,
                right: width - PAD - 8,
                bottom: y + 5,
            });
            y += 9;
        } else {
            rects.push(RECT {
                left: PAD,
                top: y,
                right: width - PAD,
                bottom: y + ROW,
            });
            y += ROW;
        }
    }
    rects
}

fn place(cursor: POINT, width: i32, height: i32) -> (i32, i32) {
    let (left, top, area_w, area_h) = deskpin::work_area();
    let mut x = cursor.x;
    let mut y = cursor.y;
    if x + width > left + area_w {
        x = left + area_w - width;
    }
    if y + height > top + area_h {
        y = cursor.y - height;
    }
    (x.max(left), y.max(top))
}

fn register_class() {
    let mut ready = CLASS_READY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if *ready {
        return;
    }
    let class = wide(CLASS_NAME);
    let window = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(menu_proc),
        hInstance: deskpin::module_handle(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&window);
    }
    *ready = true;
}

fn fill_round(dc: HDC, rect: RECT, color: COLORREF, radius: i32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(dc, brush.into());
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(brush.into());
    }
}

fn hover_at(x: i32, y: i32) -> isize {
    let session = SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(session) = session.as_ref() else {
        return -1;
    };
    session
        .rects
        .iter()
        .enumerate()
        .find(|(index, rect)| {
            session.entries[*index].enabled
                && !session.entries[*index].label.is_empty()
                && x >= rect.left
                && x < rect.right
                && y >= rect.top
                && y < rect.bottom
        })
        .map(|(index, _)| index as isize)
        .unwrap_or(-1)
}

fn set_hover(hwnd: HWND, hover: isize) {
    let changed = {
        let mut session = SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = session.as_mut() else {
            return;
        };
        if session.hover == hover {
            false
        } else {
            session.hover = hover;
            true
        }
    };
    if changed {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn choose(hwnd: HWND, hover: isize) {
    let id = {
        let mut session = SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = session.as_mut() else {
            return;
        };
        if hover < 0 {
            return;
        }
        let entry = &session.entries[hover as usize];
        if !entry.enabled {
            return;
        }
        session.result = entry.id;
        session.done = true;
        entry.id
    };
    if id != 0 {
        unsafe {
            let _ = ReleaseCapture();
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn close_menu(hwnd: HWND) {
    if let Some(session) = SESSION
        .lock()
        .ok()
        .and_then(|mut session| session.as_mut().map(|session| session as *mut Session))
    {
        unsafe {
            (*session).done = true;
        }
    }
    unsafe {
        let _ = ReleaseCapture();
        let _ = DestroyWindow(hwnd);
    }
}

fn move_hover(hwnd: HWND, delta: isize) {
    let hover = {
        let session = SESSION.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = session.as_ref() else {
            return;
        };
        let enabled: Vec<isize> = session
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.enabled && !entry.label.is_empty())
            .map(|(index, _)| index as isize)
            .collect();
        if enabled.is_empty() {
            return;
        }
        let current = enabled.iter().position(|index| *index == session.hover);
        let next = match current {
            Some(position) => enabled[(position as isize + delta).rem_euclid(enabled.len() as isize) as usize],
            None => {
                if delta < 0 {
                    *enabled.last().unwrap()
                } else {
                    enabled[0]
                }
            }
        };
        next
    };
    set_hover(hwnd, hover);
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut paint = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let dc = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut paint);
            paint_menu(dc, hwnd);
            let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            set_hover(hwnd, hover_at((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let hover = hover_at((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32);
            if hover >= 0 {
                choose(hwnd, hover);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            let mut point = cursor;
            let _ = ScreenToClient(hwnd, &mut point);
            if point.x < 0 || point.y < 0 || point.x >= client.right || point.y >= client.bottom {
                close_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match w.0 as u16 {
                value if value == VK_ESCAPE.0 => close_menu(hwnd),
                value if value == VK_DOWN.0 => move_hover(hwnd, 1),
                value if value == VK_UP.0 => move_hover(hwnd, -1),
                value if value == VK_RETURN.0 => {
                    let hover = SESSION
                        .lock()
                        .ok()
                        .and_then(|session| session.as_ref().map(|session| session.hover))
                        .unwrap_or(-1);
                    choose(hwnd, hover);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hover = SESSION
                .lock()
                .ok()
                .and_then(|session| session.as_ref().map(|session| session.hover))
                .unwrap_or(-1);
            let cursor = if hover >= 0 { IDC_HAND } else { IDC_ARROW };
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(
                    LoadCursorW(None, cursor).unwrap_or_default(),
                ));
            }
            LRESULT(1)
        }
        WM_ACTIVATE => {
            if (w.0 & 0xFFFF) == 0 {
                close_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(session) = SESSION.lock().ok().and_then(|mut session| session.as_mut().map(|s| s as *mut Session))
            {
                unsafe { (*session).done = true };
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn paint_menu(dc: HDC, hwnd: HWND) {
    let Some(guard) = SESSION.lock().ok() else {
        return;
    };
    let Some(session) = guard.as_ref() else {
        return;
    };
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
        let brush = CreateSolidBrush(PAGE);
        FillRect(dc, &client, brush);
        let _ = DeleteObject(brush.into());
        let pen = CreatePen(PS_SOLID, 1, LINE);
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(dc, 0, 0, client.right - 1, client.bottom - 1, 48, 48);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
        SetBkMode(dc, windows::Win32::Graphics::Gdi::TRANSPARENT);
        let old_font = SelectObject(dc, HFONT(session.font as *mut _).into());
        for (index, entry) in session.entries.iter().enumerate() {
            let rect = session.rects[index];
            if entry.label.is_empty() {
                let brush = CreateSolidBrush(LINE);
                FillRect(dc, &rect, brush);
                let _ = DeleteObject(brush.into());
                continue;
            }
            if session.hover == index as isize && entry.enabled {
                fill_round(dc, rect, HOVER, rect.bottom - rect.top);
            }
            SetTextColor(dc, if entry.enabled { INK } else { MUTED });
            let mut text_rect = rect;
            text_rect.left += 16;
            text_rect.right -= 12;
            let mut text = wide(&entry.label);
            let end = text.len().saturating_sub(1);
            let _ = DrawTextW(
                dc,
                &mut text[..end],
                &mut text_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
        }
        SelectObject(dc, old_font);
    }
}
