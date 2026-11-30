use windows_sys::Win32::{
    Foundation::HINSTANCE,
    Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HDC, SetDIBitsToDevice},
    UI::WindowsAndMessaging::{
        GetSystemMetrics, HICON, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON,
    },
};

const ICON_RESOURCE_ID: u16 = 101;
const LOGO_WIDTH: u16 = 240;
const LOGO_HEIGHT: u16 = 120;
const HOME_LOGO: &[u8; LOGO_WIDTH as usize * LOGO_HEIGHT as usize * 3] =
    include_bytes!("../../../../../assets/windows/home-logo.bgr");

pub(super) fn window_icon(instance: HINSTANCE, small: bool) -> HICON {
    let (horizontal, vertical) = if small {
        (SM_CXSMICON, SM_CYSMICON)
    } else {
        (SM_CXICON, SM_CYICON)
    };
    // SAFETY: The integer resource ID is encoded as MAKEINTRESOURCEW. The shared icon
    // belongs to the executable module and stays valid for the lifetime of its window class.
    unsafe {
        LoadImageW(
            instance,
            usize::from(ICON_RESOURCE_ID) as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(horizontal),
            GetSystemMetrics(vertical),
            LR_SHARED,
        )
    }
}

pub(super) fn paint_home_logo(dc: HDC, width: i32, height: i32, top: i32) -> bool {
    if width < i32::from(LOGO_WIDTH) + 64 || height < top + i32::from(LOGO_HEIGHT) + 56 {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: i32::from(LOGO_WIDTH),
            biHeight: -i32::from(LOGO_HEIGHT),
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        // SAFETY: A zeroed RGBQUAD is valid. A 24-bit DIB has no palette.
        bmiColors: [unsafe { std::mem::zeroed() }],
    };
    // SAFETY: The static image contains all scan lines. The rows are top-down BGR and
    // 240 × 3 is aligned to a DWORD. The device context is valid during native Home painting.
    unsafe {
        SetDIBitsToDevice(
            dc,
            32,
            top + 24,
            u32::from(LOGO_WIDTH),
            u32::from(LOGO_HEIGHT),
            0,
            0,
            0,
            u32::from(LOGO_HEIGHT),
            HOME_LOGO.as_ptr().cast(),
            &raw const info,
            DIB_RGB_COLORS,
        ) != 0
    }
}
