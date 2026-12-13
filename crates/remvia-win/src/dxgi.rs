//! Bildschirmaufnahme für den Helfer (SYSTEM in der Konsolen-Sitzung).
//!
//! Primär DXGI Desktop Duplication; ist sie nicht verfügbar (manche
//! Hybrid-Grafik, Remote-Treiber), GDI (`BitBlt`). Beide folgen dem
//! Eingabe-Desktop: Wechselt Windows auf den gesicherten Desktop
//! (Sperrbildschirm, Anmeldung, UAC) oder zurück, hängt sich der Thread um
//! und die Aufnahme wird neu angelegt.
//!
//! Desktop Duplication liefert den Mauszeiger getrennt; er wird hier ins
//! Bild gezeichnet. Ein [`Grabber`] gehört zu genau einem Thread (der
//! Thread wird an den Desktop gehängt und darf keine Fenster besitzen).

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tracing::{debug, info, warn};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HMODULE, POINT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            },
            Dxgi::{
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
                DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
                DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
            },
            Gdi::{
                BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
                ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP,
                HDC, HGDIOBJ, HMONITOR, MONITORINFO, SRCCOPY,
            },
        },
        UI::WindowsAndMessaging::{
            DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
        },
    },
};

use crate::desktop::{attach_input_desktop, input_desktop_changed};

/// Ein Bild im Format BGRA, Zeilen ohne Lücken (`stride == width * 4`).
pub struct Frame {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

/// So oft höchstens prüfen, ob der Eingabe-Desktop gewechselt hat.
const DESKTOP_CHECK: Duration = Duration::from_millis(250);

/// Nimmt einen Bildschirm (`HMONITOR` als Zahl, wie `remvia_input::Monitor::id`) auf.
pub struct Grabber {
    monitor: isize,
    backend: Option<Backend>,
    /// DXGI wird hier grundsätzlich nicht unterstützt → gleich GDI.
    gdi_only: bool,
    /// Fehlschläge von DXGI in Folge; danach vorübergehend GDI.
    dxgi_failures: u32,
    last_check: Instant,
    /// Zuletzt gemeldeter Fehler (nicht jedes Mal loggen).
    last_error: Option<String>,
}

enum Backend {
    Dxgi(Box<Duplication>),
    Gdi(Gdi),
}

impl Grabber {
    pub fn new(monitor: u64) -> Self {
        Self {
            monitor: monitor as isize,
            backend: None,
            gdi_only: false,
            dxgi_failures: 0,
            last_check: Instant::now(),
            last_error: None,
        }
    }

    /// Wartet höchstens `timeout` auf ein neues Bild. `Ok(None)`: nichts
    /// Neues (oder Aufnahme wird gerade neu angelegt). Fehler nur, wenn sich
    /// gar nichts aufnehmen lässt.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Frame>> {
        if self.last_check.elapsed() >= DESKTOP_CHECK {
            self.last_check = Instant::now();
            if self.backend.is_some() && input_desktop_changed() {
                info!("Eingabe-Desktop gewechselt, Aufnahme wird neu angelegt");
                self.backend = None;
                self.dxgi_failures = 0;
            }
        }
        if self.backend.is_none() {
            match self.open() {
                Ok(b) => {
                    self.backend = Some(b);
                    self.last_error = None;
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    if self.last_error.as_deref() != Some(msg.as_str()) {
                        warn!("Aufnahme nicht möglich, neuer Versuch: {msg}");
                        self.last_error = Some(msg);
                    }
                    std::thread::sleep(timeout.min(Duration::from_millis(250)));
                    return Ok(None);
                }
            }
        }
        let res = match self.backend.as_mut().expect("Backend vorhanden") {
            Backend::Dxgi(d) => d.next(timeout),
            Backend::Gdi(g) => g.next(timeout),
        };
        match res {
            Ok(f) => Ok(f),
            Err(e) => {
                debug!("Aufnahme neu anlegen: {e:#}");
                self.backend = None;
                Ok(None)
            }
        }
    }

    fn open(&mut self) -> Result<Backend> {
        let desktop = attach_input_desktop()?;
        // Vorübergehende DXGI-Fehler (z. B. während eines Desktop- oder
        // Moduswechsels) erneut versuchen; erst nach vielen in Folge GDI.
        if !self.gdi_only && self.dxgi_failures < MAX_DXGI_FAILURES {
            match Duplication::new(self.monitor) {
                Ok(d) => {
                    info!("Aufnahme per DXGI auf Desktop „{desktop}“");
                    self.dxgi_failures = 0;
                    return Ok(Backend::Dxgi(Box::new(d)));
                }
                Err(e) if is_unsupported(&e) => {
                    warn!("DXGI Desktop Duplication nicht unterstützt ({e:#}), nehme GDI");
                    self.gdi_only = true;
                }
                Err(e) => {
                    self.dxgi_failures += 1;
                    if self.dxgi_failures < MAX_DXGI_FAILURES {
                        return Err(e);
                    }
                    warn!("DXGI scheitert wiederholt ({e:#}), nehme vorerst GDI");
                }
            }
        }
        let g = Gdi::new(self.monitor)?;
        info!("Aufnahme per GDI auf Desktop „{desktop}“");
        Ok(Backend::Gdi(g))
    }
}

/// So viele DXGI-Fehlschläge in Folge (je ~250 ms Abstand), dann GDI
/// bis zum nächsten Desktop-Wechsel.
const MAX_DXGI_FAILURES: u32 = 20;

/// DXGI grundsätzlich nicht verfügbar (nicht nur vorübergehend).
fn is_unsupported(e: &anyhow::Error) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
    e.chain()
        .filter_map(|c| c.downcast_ref::<windows::core::Error>())
        .any(|w| w.code() == DXGI_ERROR_UNSUPPORTED)
}

// ------------------------------------------------------------------ DXGI

struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// Letztes Bild ohne Mauszeiger.
    image: Vec<u8>,
    width: usize,
    height: usize,
    pointer: Pointer,
}

#[derive(Default)]
struct Pointer {
    visible: bool,
    x: i32,
    y: i32,
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    shape: Vec<u8>,
}

impl Duplication {
    fn new(monitor: isize) -> Result<Self> {
        let (adapter, output) = find_output(monitor)?;
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("D3D11CreateDevice")?;
        let device = device.context("kein D3D11-Gerät")?;
        let context = context.context("kein D3D11-Kontext")?;
        let dup = unsafe { output.DuplicateOutput(&device) }.context("DuplicateOutput")?;
        Ok(Self {
            device,
            context,
            dup,
            staging: None,
            image: Vec::new(),
            width: 0,
            height: 0,
            pointer: Pointer::default(),
        })
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Frame>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { self.dup.AcquireNextFrame(timeout.as_millis() as u32, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => bail!("Zugriff verloren (Desktop-Wechsel)"),
            Err(e) => return Err(e).context("AcquireNextFrame"),
        }
        let res = self.process(&info, resource);
        let _ = unsafe { self.dup.ReleaseFrame() };
        let changed = res?;
        if !changed || self.image.is_empty() {
            return Ok(None);
        }
        let mut data = self.image.clone();
        self.pointer.draw(&mut data, self.width, self.height);
        Ok(Some(Frame { data, width: self.width, height: self.height, stride: self.width * 4 }))
    }

    /// Übernimmt Bild und Mauszeiger; `true`, wenn sich etwas geändert hat.
    fn process(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, resource: Option<IDXGIResource>) -> Result<bool> {
        let mut changed = false;
        if info.LastMouseUpdateTime != 0 {
            let pos = info.PointerPosition;
            self.pointer.visible = pos.Visible.as_bool();
            self.pointer.x = pos.Position.x;
            self.pointer.y = pos.Position.y;
            changed = true;
        }
        if info.PointerShapeBufferSize > 0 {
            let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
            let mut needed = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            unsafe {
                self.dup.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr().cast(), &mut needed, &mut shape)
            }
            .context("GetFramePointerShape")?;
            buf.truncate(needed as usize);
            self.pointer.kind = shape.Type;
            self.pointer.width = shape.Width;
            self.pointer.height = shape.Height;
            self.pointer.pitch = shape.Pitch;
            self.pointer.shape = buf;
            changed = true;
        }
        // Ohne bisheriges Bild auch dann kopieren, wenn sich nur der Zeiger
        // bewegt hat – sonst bliebe ein unveränderter Bildschirm schwarz.
        if info.LastPresentTime != 0 || self.image.is_empty() {
            if let Some(resource) = resource {
                let texture: ID3D11Texture2D = resource.cast().context("Bild ist keine Textur")?;
                self.copy(&texture)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn copy(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let staging = match &self.staging {
            Some((t, w, h)) if *w == desc.Width && *h == desc.Height => t.clone(),
            _ => {
                let sdesc = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    MipLevels: 1,
                    ArraySize: 1,
                    ..desc
                };
                let mut t = None;
                unsafe { self.device.CreateTexture2D(&sdesc, None, Some(&mut t)) }.context("CreateTexture2D")?;
                let t = t.context("keine Textur")?;
                self.staging = Some((t.clone(), desc.Width, desc.Height));
                t
            }
        };
        unsafe { self.context.CopyResource(&staging, texture) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.context("Map")?;
        let (w, h) = (desc.Width as usize, desc.Height as usize);
        let row = w * 4;
        self.image.resize(row * h, 0);
        let pitch = mapped.RowPitch as usize;
        // SAFETY: Map liefert `h` Zeilen zu je `RowPitch` Bytes.
        let src = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h) };
        for y in 0..h {
            self.image[y * row..(y + 1) * row].copy_from_slice(&src[y * pitch..y * pitch + row]);
        }
        unsafe { self.context.Unmap(&staging, 0) };
        self.width = w;
        self.height = h;
        Ok(())
    }
}

/// DXGI-Adapter und -Ausgang des Bildschirms.
fn find_output(monitor: isize) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.context("CreateDXGIFactory1")?;
    let mut i = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
        let mut j = 0;
        while let Ok(output) = unsafe { adapter.EnumOutputs(j) } {
            let desc = unsafe { output.GetDesc() }?;
            if desc.Monitor.0 as isize == monitor {
                return Ok((adapter, output.cast().context("IDXGIOutput1")?));
            }
            j += 1;
        }
        i += 1;
    }
    Err(anyhow!("kein DXGI-Ausgang für Bildschirm {monitor:#x}"))
}

impl Pointer {
    /// Zeichnet den Zeiger in ein BGRA-Bild.
    fn draw(&self, img: &mut [u8], width: usize, height: usize) {
        if !self.visible || self.shape.is_empty() {
            return;
        }
        let kind = self.kind as i32;
        let (w, h) = if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 {
            (self.width as i32, self.height as i32 / 2)
        } else {
            (self.width as i32, self.height as i32)
        };
        let pitch = self.pitch as usize;
        for sy in 0..h {
            let y = self.y + sy;
            if y < 0 || y as usize >= height {
                continue;
            }
            for sx in 0..w {
                let x = self.x + sx;
                if x < 0 || x as usize >= width {
                    continue;
                }
                let d = (y as usize * width + x as usize) * 4;
                let px = &mut img[d..d + 4];
                if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 {
                    let s = sy as usize * pitch + sx as usize * 4;
                    let Some(src) = self.shape.get(s..s + 4) else { continue };
                    let a = src[3] as u32;
                    for c in 0..3 {
                        px[c] = ((src[c] as u32 * a + px[c] as u32 * (255 - a)) / 255) as u8;
                    }
                } else if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 {
                    let s = sy as usize * pitch + sx as usize * 4;
                    let Some(src) = self.shape.get(s..s + 4) else { continue };
                    if src[3] == 0 {
                        px[..3].copy_from_slice(&src[..3]);
                    } else {
                        for c in 0..3 {
                            px[c] ^= src[c];
                        }
                    }
                } else if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 {
                    let bit = 0x80u8 >> (sx % 8);
                    let and_byte = self.shape.get(sy as usize * pitch + sx as usize / 8);
                    let xor_byte = self.shape.get((sy + h) as usize * pitch + sx as usize / 8);
                    let (Some(&and), Some(&xor)) = (and_byte, xor_byte) else { continue };
                    let (and, xor) = (and & bit != 0, xor & bit != 0);
                    match (and, xor) {
                        (false, false) => px[..3].fill(0),
                        (false, true) => px[..3].fill(255),
                        (true, true) => px[..3].iter_mut().for_each(|c| *c = !*c),
                        (true, false) => {}
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ GDI

struct Gdi {
    screen: HDC,
    mem: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    x: i32,
    y: i32,
    width: usize,
    height: usize,
    last: Vec<u8>,
    interval: Duration,
}

impl Gdi {
    fn new(monitor: isize) -> Result<Self> {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !unsafe { GetMonitorInfoW(HMONITOR(monitor as *mut _), &mut info) }.as_bool() {
            bail!("Bildschirm {monitor:#x} unbekannt");
        }
        let r = info.rcMonitor;
        let (width, height) = ((r.right - r.left) as usize, (r.bottom - r.top) as usize);
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                bail!("GetDC fehlgeschlagen");
            }
            let mem = CreateCompatibleDC(screen);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // von oben nach unten
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    return Err(e).context("CreateDIBSection");
                }
            };
            let old = SelectObject(mem, bitmap);
            Ok(Self {
                screen,
                mem,
                bitmap,
                old,
                bits: bits as *mut u8,
                x: r.left,
                y: r.top,
                width,
                height,
                last: Vec::new(),
                interval: Duration::from_millis(33),
            })
        }
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Frame>> {
        // GDI liefert immer ein Bild: im Takt aufnehmen, Unverändertes verwerfen.
        std::thread::sleep(self.interval.min(timeout));
        unsafe {
            BitBlt(self.mem, 0, 0, self.width as i32, self.height as i32, self.screen, self.x, self.y, SRCCOPY | CAPTUREBLT)
                .context("BitBlt")?;
            self.draw_cursor();
        }
        let len = self.width * self.height * 4;
        // SAFETY: Die DIB-Section hat genau `len` Bytes (32 bpp, ohne Lücken).
        let data = unsafe { std::slice::from_raw_parts(self.bits, len) };
        if self.last.as_slice() == data {
            return Ok(None);
        }
        self.last.clear();
        self.last.extend_from_slice(data);
        Ok(Some(Frame { data: self.last.clone(), width: self.width, height: self.height, stride: self.width * 4 }))
    }

    unsafe fn draw_cursor(&self) {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 {
            return;
        }
        let mut ii = ICONINFO::default();
        let hot = if GetIconInfo(ci.hCursor, &mut ii).is_ok() {
            let _ = DeleteObject(ii.hbmMask);
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor);
            }
            POINT { x: ii.xHotspot as i32, y: ii.yHotspot as i32 }
        } else {
            POINT::default()
        };
        let _ = DrawIconEx(
            self.mem,
            ci.ptScreenPos.x - self.x - hot.x,
            ci.ptScreenPos.y - self.y - hot.y,
            ci.hCursor,
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}
