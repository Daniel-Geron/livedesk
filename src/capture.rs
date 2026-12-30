//! The live view: Windows hands over every new picture of a window, covered or not, and the newest is kept.
use crate::picture::Frame;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// The device may be used from any thread; the wrapper only tells the compiler so.
#[derive(Clone)]
struct Device(IDirect3DDevice);
unsafe impl Send for Device {}

struct Newest {
    frame: Option<Direct3D11CaptureFrame>,
    size: SizeInt32,
    count: u64,
}

pub struct Live {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    newest: Arc<Mutex<Newest>>,
    readable: Option<(ID3D11Texture2D, u32, u32)>,
}

/// Whether Windows lets this program capture windows without a yellow border. A service decides that,
/// and in case it doesn't answer, nobody should have to wait for it for long.
fn allowed_without_border() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        std::thread::spawn(|| {
            let answer = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).and_then(|request| request.join());
            let _ = ANSWER.set(answer.is_ok_and(|a| a == AppCapabilityAccessStatus::Allowed));
        });
        let start = Instant::now();
        while ANSWER.get().is_none() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    ANSWER.get().is_some_and(|allowed| *allowed)
}

impl Live {
    pub fn start(hwnd: HWND) -> Result<Live> {
        // A yellow frame around the window would catch the user's eye: better no live view than that.
        if !allowed_without_border() {
            return Err(Error::new(E_ACCESSDENIED, "capturing without a border isn't allowed"));
        }
        unsafe {
            let (mut device, mut context) = (None, None);
            for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                let made = D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context));
                if made.is_ok() {
                    break;
                }
            }
            let (device, context): (ID3D11Device, ID3D11DeviceContext) = device.zip(context).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let shared = Device(CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?);
            let item: GraphicsCaptureItem = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForWindow(hwnd)?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&shared.0, FORMAT, 3, size)?;
            let newest = Arc::new(Mutex::new(Newest { frame: None, size, count: 0 }));
            let store = newest.clone();
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                let (Some(pool), device) = (pool.as_ref(), &shared) else { return Ok(()) };
                let Ok(mut s) = store.lock() else { return Ok(()) };
                while let Ok(frame) = pool.TryGetNextFrame() {
                    let size = frame.ContentSize()?;
                    if size != s.size {
                        // The window was resized: ask for pictures of the new size.
                        s.size = size;
                        s.frame = None;
                        drop(frame);
                        pool.Recreate(&device.0, FORMAT, 3, size)?;
                        break;
                    }
                    s.frame = Some(frame);
                    s.count += 1;
                }
                Ok(())
            }))?;
            let session = pool.CreateCaptureSession(&item)?;
            session.SetIsBorderRequired(false)?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 160_000 }); // at most 60 a second
            session.StartCapture()?;
            Ok(Live { device, context, pool, session, newest, readable: None })
        }
    }

    /// Goes up with every new picture; unchanged means the window hasn't redrawn.
    pub fn count(&self) -> u64 {
        self.newest.lock().map(|n| n.count).unwrap_or(0)
    }

    pub fn read(&mut self, wait: Duration) -> Result<Frame> {
        let start = Instant::now();
        loop {
            let frame = self.newest.lock().ok().and_then(|n| n.frame.clone());
            if let Some(f) = frame {
                return self.copy(&f);
            }
            if start.elapsed() > wait {
                return Err(Error::new(E_FAIL, "the window gave no picture"));
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn copy(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Frame> {
        unsafe {
            let texture: ID3D11Texture2D = frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut d);
            if self.readable.as_ref().is_none_or(|(_, w, h)| (*w, *h) != (d.Width, d.Height)) {
                let copy = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, Format: DXGI_FORMAT_B8G8R8A8_UNORM, ..d };
                let mut t = None;
                self.device.CreateTexture2D(&copy, None, Some(&mut t))?;
                self.readable = t.map(|t| (t, d.Width, d.Height));
            }
            let target = &self.readable.as_ref().ok_or_else(|| Error::from_hresult(E_FAIL))?.0;
            let size = frame.ContentSize()?;
            let (w, h) = (size.Width.min(d.Width as i32), size.Height.min(d.Height as i32));
            self.context.CopyResource(target, &texture);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let line = w as usize * 4;
            let mut bgra = Vec::with_capacity(line * h as usize);
            for y in 0..h as usize {
                bgra.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), line));
            }
            self.context.Unmap(target, 0);
            Ok(Frame { w, h, bgra })
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The window as people see it, without the invisible border around it.
pub fn visible_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(hwnd, &mut r);
        }
    }
    r
}

fn draw(w: i32, h: i32, paint: impl FnOnce(HDC) -> bool) -> Option<Frame> {
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0);
        let frame = bitmap.ok().and_then(|b| {
            let old = SelectObject(dc, b.into());
            let ok = paint(dc);
            let _ = GdiFlush();
            let f = ok.then(|| Frame { w, h, bgra: std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec() });
            SelectObject(dc, old);
            let _ = DeleteObject(b.into());
            f
        });
        let _ = DeleteDC(dc);
        frame
    }
}

/// One picture of a window, for menus and as the fallback when there's no live view.
pub fn print(hwnd: HWND) -> Option<Frame> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    let whole = draw(r.right - r.left, r.bottom - r.top, |dc| unsafe { PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2)) }.as_bool())?;
    let v = visible_rect(hwnd);
    Some(whole.cut(v.left - r.left, v.top - r.top, v.right - v.left, v.bottom - v.top))
}

/// What's on the monitors right now.
pub fn screen(r: RECT) -> Option<Frame> {
    draw(r.right - r.left, r.bottom - r.top, |dc| unsafe {
        let from = GetDC(None);
        let ok = BitBlt(dc, 0, 0, r.right - r.left, r.bottom - r.top, Some(from), r.left, r.top, SRCCOPY | CAPTUREBLT).is_ok();
        ReleaseDC(None, from);
        ok
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    /// Only runs when asked for (--ignored), because it needs a desktop. Its window is outside of all
    /// monitors and has no taskbar button, so nobody sees it.
    #[test]
    #[ignore]
    fn the_live_view_works_on_this_pc() {
        extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            let start = Instant::now();
            println!("allowed without a border: {} ({} ms)", allowed_without_border(), start.elapsed().as_millis());
            let class = WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: w!("livedesk test"), ..Default::default() };
            RegisterClassW(&class);
            let owner = CreateWindowExW(WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_POPUP, -30000, -30000, 10, 10, None, None, None, None).unwrap();
            let look = WS_EX_NOACTIVATE | WS_EX_LAYERED;
            let h = CreateWindowExW(look, class.lpszClassName, w!(""), WS_POPUP, -30000, -30000, 640, 480, Some(owner), None, None, None).unwrap();
            // Windows doesn't let programs paint outside of the monitors, but takes a finished picture.
            draw(640, 480, |dc| {
                let brush = CreateSolidBrush(COLORREF(0x00_3C_78_F0));
                FillRect(dc, &RECT { left: 0, top: 0, right: 640, bottom: 480 }, brush);
                let (size, corner) = (SIZE { cx: 640, cy: 480 }, POINT::default());
                UpdateLayeredWindow(h, None, None, Some(&size), Some(dc), Some(&corner), COLORREF(0), None, ULW_OPAQUE).unwrap();
                true
            });
            let front = GetForegroundWindow();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let start = Instant::now();
            let mut live = Live::start(h).expect("no live view");
            let started = start.elapsed().as_millis();
            let frame = live.read(Duration::from_secs(3)).expect("no picture");
            println!("started in {started} ms, first picture after {} ms", start.elapsed().as_millis());
            let start = Instant::now();
            for _ in 0..50 {
                live.read(Duration::ZERO).unwrap();
            }
            println!("reading one takes {:.2} ms", start.elapsed().as_secs_f64() * 1000.0 / 50.0);
            assert_eq!((frame.w, frame.h), (640, 480));
            assert_eq!(&frame.bgra[(240 * 640 + 320) * 4..][..3], [0x3C, 0x78, 0xF0]);
            assert_eq!(front, GetForegroundWindow());
            drop(live);
            let _ = DestroyWindow(owner);
        }
    }
}
