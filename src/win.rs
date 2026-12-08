//! Integración con Win32: ventanas hijas donde mpv dibuja el vídeo, foco del teclado y
//! un "job object" para que mpv/streamlink se cierren siempre junto con la app.

use std::sync::OnceLock;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GetWindowLongPtrW,
    RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_RBUTTONUP, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("PurpuraVideoHost");

/// Identificador de ventana como entero, para poder guardarlo y enviarlo entre hilos.
pub type RawHwnd = isize;

fn hwnd(raw: RawHwnd) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// Gesto del ratón sobre el vídeo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoMouse {
    Click,
    DoubleClick,
    RightClick,
    /// Pasos de rueda: positivos hacia arriba.
    Wheel(i32),
}

impl VideoMouse {
    /// Los mismos gestos cuando los manda mpv (por su input.conf).
    pub fn from_mpv(name: &str) -> Option<Self> {
        Some(match name {
            "click" => Self::Click,
            "dblclick" => Self::DoubleClick,
            "rclick" => Self::RightClick,
            "wheel_up" => Self::Wheel(1),
            "wheel_down" => Self::Wheel(-1),
            _ => return None,
        })
    }
}

/// Botón del ratón → gesto. El segundo clic de un doble clic llega como `WM_LBUTTONDBLCLK`
/// en lugar de `WM_LBUTTONDOWN` (la clase tiene `CS_DBLCLKS`).
fn gesture(msg: u32) -> Option<VideoMouse> {
    match msg {
        WM_LBUTTONDOWN => Some(VideoMouse::Click),
        WM_LBUTTONDBLCLK => Some(VideoMouse::DoubleClick),
        WM_RBUTTONUP => Some(VideoMouse::RightClick),
        _ => None,
    }
}

/// Una muesca de rueda (`WHEEL_DELTA`).
const WHEEL_NOTCH: i32 = 120;

/// Suma el giro de rueda al resto pendiente y devuelve (pasos completos, nuevo resto). Las
/// ruedas de alta resolución y los touchpads mandan fracciones de muesca.
pub fn wheel_steps(rest: i32, delta: i32) -> (i32, i32) {
    let total = rest + delta;
    (total / WHEEL_NOTCH, total % WHEEL_NOTCH)
}

/// Tiempo de doble clic de Windows (ajustable en el Panel de control).
pub fn double_click_time() -> std::time::Duration {
    // SAFETY: llamada sin argumentos que sólo lee un ajuste del sistema.
    let ms = unsafe { GetDoubleClickTime() };
    std::time::Duration::from_millis(u64::from(ms.clamp(100, 5000)))
}

/// Indica si Windows tiene activadas las animaciones de interfaz (Accesibilidad → Efectos
/// visuales). Si la consulta al sistema falla, devuelve `true`.
pub fn system_animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    use windows::core::BOOL;

    let mut enabled = BOOL(1);
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` escribe un `BOOL` en `pvParam`; `&raw mut enabled`
    // apunta a memoria válida, alineada y viva durante toda la llamada.
    let res = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    match res {
        Ok(()) => enabled.as_bool(),
        Err(_) => true,
    }
}

/// Actividad de puntero sobre la ventana del vídeo (para mostrar/ocultar la capa sin egui).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostHover {
    Move,
    Leave,
}

type MouseSink = Box<dyn Fn(RawHwnd, VideoMouse) + Send + Sync>;
type HoverSink = Box<dyn Fn(RawHwnd, HostHover) + Send + Sync>;
static MOUSE_SINK: OnceLock<MouseSink> = OnceLock::new();
static HOVER_SINK: OnceLock<HoverSink> = OnceLock::new();

const WM_MOUSELEAVE: u32 = 0x02A3;

thread_local! {
    static TRACKED_HOSTS: std::cell::RefCell<std::collections::HashSet<RawHwnd>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Quién recibe los gestos del ratón sobre el vídeo. mpv, incrustado, deja su propia ventana
/// desactivada, así que el ratón llega a la nuestra, que la contiene.
pub fn on_video_mouse(sink: impl Fn(RawHwnd, VideoMouse) + Send + Sync + 'static) {
    let _ = MOUSE_SINK.set(Box::new(sink));
}

/// Quién recibe los avisos de movimiento o salida del puntero sobre el vídeo.
pub fn on_host_hover(sink: impl Fn(RawHwnd, HostHover) + Send + Sync + 'static) {
    let _ = HOVER_SINK.set(Box::new(sink));
}

/// Comprueba si el cursor cambió de coordenadas de pantalla desde el último movimiento procesado,
/// convirtiendo `(x, y)` en coordenadas de cliente de `hwnd` mediante `ClientToScreen`.
///
/// Sirve para ignorar los `WM_MOUSEMOVE` que Windows sintetiza con la misma posición tras
/// `ShowWindow(SW_HIDE)` o `SetWindowPos` y evitar bucles mostrar/ocultar en reposo.
pub(crate) fn cursor_moved_client(hwnd: HWND, x: i32, y: i32) -> bool {
    use std::cell::Cell;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;

    thread_local! {
        static LAST_CURSOR: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    }
    let mut pt = POINT { x, y };
    // SAFETY: `hwnd` es una ventana viva de este hilo y `pt` apunta a memoria válida en pila.
    if !unsafe { ClientToScreen(hwnd, &mut pt) }.as_bool() {
        return true;
    }
    let pos = (pt.x, pt.y);
    LAST_CURSOR.with(|last| {
        if last.get() == Some(pos) {
            false
        } else {
            last.set(Some(pos));
            true
        }
    })
}

extern "system" fn host_wndproc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use std::sync::atomic::{AtomicI32, Ordering};
    // Fracción de muesca pendiente (sólo se usa en el hilo de la interfaz).
    static WHEEL_REST: AtomicI32 = AtomicI32::new(0);
    let raw = h.0 as RawHwnd;
    match msg {
        WM_MOUSEMOVE => {
            let need_track = TRACKED_HOSTS.with(|s| s.borrow_mut().insert(raw));
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: h,
                    dwHoverTime: 0,
                };
                // SAFETY: `h` es la ventana host viva de este hilo y `tme` tiene su `cbSize`.
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if cursor_moved_client(h, x, y)
                && let Some(sink) = HOVER_SINK.get()
            {
                sink(raw, HostHover::Move);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            TRACKED_HOSTS.with(|s| {
                s.borrow_mut().remove(&raw);
            });
            if let Some(sink) = HOVER_SINK.get() {
                sink(raw, HostHover::Leave);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            TRACKED_HOSTS.with(|s| {
                s.borrow_mut().remove(&raw);
            });
        }
        _ => {}
    }
    if let Some(sink) = MOUSE_SINK.get() {
        if msg == WM_MOUSEWHEEL {
            let delta = i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
            let (steps, rest) = wheel_steps(WHEEL_REST.load(Ordering::Relaxed), delta);
            WHEEL_REST.store(rest, Ordering::Relaxed);
            if steps != 0 {
                sink(raw, VideoMouse::Wheel(steps));
            }
            return LRESULT(0);
        }
        if let Some(g) = gesture(msg) {
            sink(raw, g);
            return LRESULT(0);
        }
    }
    // SAFETY: reenviamos los mismos argumentos que nos dio el sistema al procedimiento por defecto.
    unsafe { DefWindowProcW(h, msg, wparam, lparam) }
}

fn register_class() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        // SAFETY: GetModuleHandleW(None) devuelve el módulo del propio ejecutable.
        let Ok(module) = (unsafe { GetModuleHandleW(PCWSTR::null()) }) else {
            return false;
        };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(host_wndproc),
            hInstance: module.into(),
            // SAFETY: BLACK_BRUSH es un objeto de stock que no hay que liberar.
            hbrBackground: HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `class` es una estructura completa y válida durante la llamada.
        unsafe { RegisterClassExW(&class) != 0 }
    })
}

/// Colorea el marco de la ventana (Windows 11) para que combine con la app: barra de
/// título, su texto y el borde. En Windows 10 no hace nada.
pub fn color_frame(main: RawHwnd, caption: [u8; 3], text: [u8; 3], border: [u8; 3]) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DwmSetWindowAttribute,
    };
    let colorref = |c: [u8; 3]| u32::from(c[0]) | (u32::from(c[1]) << 8) | (u32::from(c[2]) << 16);
    let h = hwnd(main);
    let dark: i32 = 1;
    let size = std::mem::size_of::<u32>() as u32;
    // SAFETY: cada valor es un entero de 4 bytes que vive durante su llamada; si el sistema
    // no conoce el atributo, devuelve un error que se ignora.
    unsafe {
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size,
        );
        for (attr, c) in [
            (DWMWA_CAPTION_COLOR, caption),
            (DWMWA_TEXT_COLOR, text),
            (DWMWA_BORDER_COLOR, border),
        ] {
            let value = colorref(c);
            let _ = DwmSetWindowAttribute(h, attr, (&raw const value).cast(), size);
        }
    }
}

/// Ventanas principales visibles de este proceso (la de la app y la del chat aparte).
pub fn own_top_windows() -> Vec<RawHwnd> {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY: `data` es el puntero al Vec que pasa `own_top_windows`, vivo durante
        // EnumWindows; las consultas sobre `h` sólo leen.
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() {
                (*(data.0 as *mut Vec<RawHwnd>)).push(h.0 as RawHwnd);
            }
        }
        BOOL(1)
    }

    let mut found: Vec<RawHwnd> = Vec::new();
    // SAFETY: el callback sólo usa el puntero mientras dura la llamada.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&raw mut found as isize));
    }
    found
}

/// Añade WS_CLIPCHILDREN a la ventana principal para que egui (OpenGL) no pinte encima del vídeo.
pub fn prepare_parent(parent: RawHwnd) {
    let h = hwnd(parent);
    // SAFETY: `parent` es la ventana principal viva, propiedad de este hilo.
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let wanted = style | (WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0) as isize;
        if wanted != style {
            SetWindowLongPtrW(h, GWL_STYLE, wanted);
        }
    }
}

/// Crea una ventana hija (oculta) donde mpv dibujará. Debe llamarse en el hilo de la interfaz.
pub fn create_video_host(parent: RawHwnd) -> anyhow::Result<RawHwnd> {
    anyhow::ensure!(
        register_class(),
        "no se pudo registrar la clase de ventana del vídeo"
    );
    // SAFETY: GetModuleHandleW(None) devuelve el módulo del propio ejecutable.
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }?;
    // SAFETY: la clase está registrada y `parent` es una ventana válida de este hilo.
    let child = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!("video"),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            16,
            16,
            Some(hwnd(parent)),
            None,
            Some(module.into()),
            None,
        )
    }?;
    Ok(child.0 as RawHwnd)
}

/// Rectángulo en píxeles físicos relativo al área cliente de la ventana principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Partes de `overlays` (píxeles de la ventana principal) que caen sobre `video`, en
/// coordenadas de la propia ventana del vídeo.
pub fn holes_in(video: PixelRect, overlays: &[PixelRect]) -> Vec<PixelRect> {
    overlays
        .iter()
        .filter_map(|o| {
            let x0 = o.x.max(video.x);
            let y0 = o.y.max(video.y);
            let x1 = (o.x + o.w).min(video.x + video.w);
            let y1 = (o.y + o.h).min(video.y + video.h);
            (x1 > x0 && y1 > y0).then(|| PixelRect {
                x: x0 - video.x,
                y: y0 - video.y,
                w: x1 - x0,
                h: y1 - y0,
            })
        })
        .collect()
}

/// Recorta la ventana del vídeo (de `w`×`h`) en esos rectángulos para que se vea lo que la
/// app dibuja debajo (menús, avisos). Sin rectángulos vuelve a verse entera.
pub fn cut_holes(host: RawHwnd, w: i32, h: i32, holes: &[PixelRect]) {
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, HGDIOBJ, RGN_DIFF, SetWindowRgn,
    };
    // SAFETY: `host` es una ventana hija nuestra. Las regiones se crean aquí: las de los
    // agujeros se liberan tras usarlas y la final pasa al sistema si SetWindowRgn la acepta
    // (si no, se libera).
    unsafe {
        if holes.is_empty() {
            let _ = SetWindowRgn(hwnd(host), None, true);
            return;
        }
        let region = CreateRectRgn(0, 0, w, h);
        if region.is_invalid() {
            return;
        }
        for r in holes {
            let hole = CreateRectRgn(r.x, r.y, r.x + r.w, r.y + r.h);
            if !hole.is_invalid() {
                CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF);
                let _ = DeleteObject(HGDIOBJ(hole.0));
            }
        }
        if SetWindowRgn(hwnd(host), Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
    }
}

/// Coloca y muestra la ventana del vídeo.
pub fn place(host: RawHwnd, rect: PixelRect) {
    // SAFETY: `host` es una ventana hija creada por nosotros y aún no destruida.
    let _ = unsafe {
        SetWindowPos(
            hwnd(host),
            None,
            rect.x,
            rect.y,
            rect.w.max(1),
            rect.h.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
}

/// Coloca y muestra la ventana del vídeo detrás de `behind` en el orden Z.
pub fn place_behind(host: RawHwnd, behind: RawHwnd, rect: PixelRect) {
    // SAFETY: `host` y `behind` son ventanas hijas creadas por nosotros; si alguna ya no
    // existe, Win32 devuelve error sin efectos secundarios y se ignora.
    let _ = unsafe {
        SetWindowPos(
            hwnd(host),
            Some(hwnd(behind)),
            rect.x,
            rect.y,
            rect.w.max(1),
            rect.h.max(1),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
}

/// Coloca y muestra la ventana del vídeo al frente del orden Z respecto a sus hermanas.
pub fn place_above(host: RawHwnd, rect: PixelRect) {
    // SAFETY: `host` es una ventana hija creada por nosotros y aún no destruida; `None`
    // equivale a `HWND_TOP` al omitir `SWP_NOZORDER`.
    let _ = unsafe {
        SetWindowPos(
            hwnd(host),
            None,
            rect.x,
            rect.y,
            rect.w.max(1),
            rect.h.max(1),
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
}

pub fn hide(host: RawHwnd) {
    // SAFETY: `host` es una ventana hija creada por nosotros y aún no destruida.
    unsafe {
        let _ = ShowWindow(hwnd(host), SW_HIDE);
    }
}

pub fn destroy(host: RawHwnd) {
    // SAFETY: `host` es una ventana hija creada por nosotros; tras esto no se vuelve a usar.
    unsafe {
        let _ = DestroyWindow(hwnd(host));
    }
}

/// Devuelve el foco del teclado a la ventana principal si lo tiene otra (p. ej. la de mpv).
pub fn reclaim_focus(main: RawHwnd) {
    // SAFETY: llamadas sin punteros; `main` es la ventana principal de este hilo.
    unsafe {
        if GetFocus() != hwnd(main) {
            let _ = SetFocus(Some(hwnd(main)));
        }
    }
}

/// Mete este proceso en un job que mata a todos sus hijos (mpv, streamlink) cuando la app
/// termina, incluso si se cierra de forma inesperada.
pub fn kill_children_on_exit() {
    static JOB: OnceLock<isize> = OnceLock::new();
    JOB.get_or_init(|| {
        // SAFETY: creamos un job anónimo; el handle se guarda en un static y nunca se cierra,
        // de modo que el sistema lo cierra (y mata a los hijos) al terminar el proceso.
        unsafe {
            let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
                log::warn!("no se pudo crear el job object");
                return 0;
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set.is_err() {
                log::warn!("no se pudo configurar el job object");
                return 0;
            }
            if let Err(err) = AssignProcessToJobObject(job, GetCurrentProcess()) {
                log::warn!("no se pudo asignar el proceso al job object: {err}");
            }
            let raw: HANDLE = job;
            raw.0 as isize
        }
    });
}

/// Espera hasta `timeout` a que el proceso `pid` termine (para relevo tras actualizar).
pub fn wait_for_process_exit(pid: u32, timeout: std::time::Duration) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: `OpenProcess(PROCESS_SYNCHRONIZE, ...)` abre un handle de sólo sincronización y se
    // cierra siempre con `CloseHandle` antes de salir.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return;
        };
        let _ = WaitForSingleObject(handle, ms);
        let _ = CloseHandle(handle);
    }
}

/// Lanza el nuevo `Purpura.exe` fuera del Job Object actual (`CREATE_BREAKAWAY_FROM_JOB`) para
/// que no muera al cerrarse la instancia antigua.
pub fn spawn_relaunch_breakaway(exe: &std::path::Path, old_pid: u32) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

    std::process::Command::new(exe)
        .arg("--tras-actualizar")
        .arg(old_pid.to_string())
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB.0)
        .spawn()
        .with_context(|| format!("relanzar {}", exe.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_messages_become_video_gestures() {
        assert_eq!(gesture(WM_LBUTTONDOWN), Some(VideoMouse::Click));
        assert_eq!(gesture(WM_LBUTTONDBLCLK), Some(VideoMouse::DoubleClick));
        assert_eq!(gesture(WM_RBUTTONUP), Some(VideoMouse::RightClick));
        assert_eq!(gesture(0x0200), None); // WM_MOUSEMOVE
        assert_eq!(
            VideoMouse::from_mpv("dblclick"),
            Some(VideoMouse::DoubleClick)
        );
        assert_eq!(
            VideoMouse::from_mpv("wheel_down"),
            Some(VideoMouse::Wheel(-1))
        );
        assert_eq!(VideoMouse::from_mpv("key"), None);
    }

    #[test]
    fn popups_over_the_video_become_holes_in_its_window() {
        let video = PixelRect {
            x: 100,
            y: 50,
            w: 800,
            h: 450,
        };
        // Un menú que asoma por la esquina superior izquierda del vídeo.
        let menu = PixelRect {
            x: 60,
            y: 40,
            w: 300,
            h: 120,
        };
        // Un aviso lejos del vídeo.
        let away = PixelRect {
            x: 0,
            y: 600,
            w: 200,
            h: 40,
        };
        assert_eq!(
            holes_in(video, &[menu, away]),
            vec![PixelRect {
                x: 0,
                y: 0,
                w: 260,
                h: 110
            }]
        );
        assert!(holes_in(video, &[away]).is_empty());
    }

    #[test]
    fn wheel_counts_whole_notches_and_keeps_fractions() {
        assert_eq!(wheel_steps(0, 120), (1, 0));
        assert_eq!(wheel_steps(0, -240), (-2, 0));
        assert_eq!(wheel_steps(0, 0), (0, 0));
        // Touchpad: tres tercios de muesca hacen un paso.
        assert_eq!(wheel_steps(0, 40), (0, 40));
        assert_eq!(wheel_steps(40, 40), (0, 80));
        assert_eq!(wheel_steps(80, 40), (1, 0));
        // Cambiar de sentido descuenta lo acumulado.
        assert_eq!(wheel_steps(80, -120), (0, -40));
    }

    #[test]
    fn wait_for_process_exit_ignores_zero_self_and_waits_for_child() {
        wait_for_process_exit(0, std::time::Duration::from_millis(50));
        wait_for_process_exit(std::process::id(), std::time::Duration::from_millis(50));

        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .expect("lanzar cmd de prueba");
        wait_for_process_exit(child.id(), std::time::Duration::from_secs(5));
        let status = child.wait().expect("recoger hijo");
        assert!(status.success());
    }
}
