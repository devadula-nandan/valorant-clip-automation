//! Manifest (visual styles, per-monitor DPI, Windows 10/11) and ffmpeg packed as .tar.xz with
//! Windows' own tar.exe (libarchive + liblzma, in System32 since Windows 10 1803). The app unpacks
//! it once with the same tar.exe, so no compression library is linked in.
use std::{env, fs, path::Path, process::Command};

fn main() {
    use embed_manifest::manifest::{ActiveCodePage, DpiAwareness, HeapType, Setting, SupportedOS::*};
    embed_manifest::embed_manifest(
        embed_manifest::new_manifest("ValorantClipper")
            .supported_os(Windows10..)
            .dpi_awareness(DpiAwareness::PerMonitorV2)
            .active_code_page(ActiveCodePage::Utf8)
            .heap_type(HeapType::SegmentHeap)
            .long_path_aware(Setting::Enabled),
    )
    .expect("manifest");

    println!("cargo:rerun-if-changed=vendor/ffmpeg.exe");
    println!("cargo:rerun-if-changed=build.rs");
    let src = Path::new("vendor/ffmpeg.exe");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("ffmpeg.tar.xz");
    let fresh = fs::metadata(&out).and_then(|o| Ok(o.modified()? > fs::metadata(src)?.modified()?)).unwrap_or(false);
    if !fresh {
        let tmp = out.with_extension("tmp");
        let ok = Command::new(r"C:\Windows\System32\tar.exe")
            .args(["--options", "xz:compression-level=9", "-cJf"]).arg(&tmp).args(["-C", "vendor", "ffmpeg.exe"])
            .status().expect("tar.exe").success();
        assert!(ok, "packing ffmpeg failed (put ffmpeg.exe in vendor/)");
        fs::rename(&tmp, &out).unwrap();
    }
}
