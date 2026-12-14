"""Builds dist/ValorantClipper/: the tray core, its OBS runtime, the WinUI window and ffmpeg.

    python build.py            build into dist/ValorantClipper
    python build.py <dir>      build into <dir> instead

Needs (build machine only): Rust with the MSVC toolchain, cargo-obs-build (cargo install
cargo-obs-build), the .NET 10 SDK, Visual Studio Build Tools (C++), and in vendor/:
ffmpeg.exe, icon.ico and client_secret.json (your Google OAuth client, never committed).
"""
import ctypes, os, shutil, struct, subprocess, sys
from ctypes import wintypes as W

ROOT = os.path.dirname(os.path.abspath(__file__))
CORE = os.path.join(ROOT, "core")
REL = os.path.join(CORE, "target", "release")
VENDOR = os.path.join(ROOT, "vendor")

# OBS plugins the recorder uses: capture (game + process audio), encoders, mp4 output.
PLUGINS = ["obs-ffmpeg", "obs-nvenc", "obs-outputs", "obs-qsv11", "obs-x264", "win-capture", "win-wasapi"]
SKIP_DLLS = {"libobs-opengl.dll", "lua51.dll"}       # OpenGL renderer and Lua scripting: unused


def run(cmd, cwd, env=None):
    print(">", " ".join(cmd))
    exe = shutil.which(cmd[0], path=(env or os.environ)["PATH"]) or cmd[0]
    subprocess.run([exe, *cmd[1:]], cwd=cwd, env=env, check=True)


def embed_icon(exe, ico):
    """RT_GROUP_ICON 1 + RT_ICON entries, so Explorer and the taskbar show the app icon."""
    data = open(ico, "rb").read()
    _, _, count = struct.unpack_from("<HHH", data, 0)
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.BeginUpdateResourceW.restype = W.HANDLE
    k32.UpdateResourceW.argtypes = [W.HANDLE, W.LPVOID, W.LPVOID, W.WORD, W.LPVOID, W.DWORD]
    k32.EndUpdateResourceW.argtypes = [W.HANDLE, W.BOOL]
    h = k32.BeginUpdateResourceW(exe, False)
    assert h, ctypes.get_last_error()
    group = struct.pack("<HHH", 0, 1, count)
    for i in range(count):
        w, hgt, colors, _, planes, bits, size, off = struct.unpack_from("<BBBBHHII", data, 6 + 16 * i)
        img = data[off:off + size]
        assert k32.UpdateResourceW(h, 3, i + 1, 0, img, len(img)), ctypes.get_last_error()     # RT_ICON
        group += struct.pack("<BBBBHHIH", w, hgt, colors, 0, planes, bits, size, i + 1)
    assert k32.UpdateResourceW(h, 14, 1, 0, group, len(group)), ctypes.get_last_error()        # RT_GROUP_ICON
    assert k32.EndUpdateResourceW(h, False), ctypes.get_last_error()


def copy_tree(src, dst):
    shutil.copytree(src, dst, ignore=shutil.ignore_patterns("*.pdb"), dirs_exist_ok=True)


def main():
    dist = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "dist", "ValorantClipper")
    for f in ("ffmpeg.exe", "icon.ico"):
        if not os.path.exists(os.path.join(VENDOR, f)):
            sys.exit(f"missing vendor/{f}")
    env = dict(os.environ)
    env["PATH"] = os.pathsep.join([os.path.join(os.path.expanduser("~"), ".cargo", "bin"),
                                   r"C:\Program Files (x86)\Microsoft Visual Studio\Installer",   # vswhere, for the AOT linker
                                   env["PATH"]])

    run(["cargo", "+stable-x86_64-pc-windows-msvc", "build", "--release"], CORE, env)
    if not os.path.exists(os.path.join(REL, "obs.dll")):
        run(["cargo", "obs-build", "build", "--out-dir", "target/release"], CORE, env)

    if os.path.exists(dist):
        shutil.rmtree(dist)          # fails while the app runs from dist: quit it first
    os.makedirs(dist)

    # Core + OBS runtime
    for f in os.listdir(REL):
        p = os.path.join(REL, f)
        if os.path.isfile(p) and (f.endswith(".dll") and f not in SKIP_DLLS or f.startswith("obs-") and f.endswith(".exe")):
            shutil.copy2(p, dist)
    shutil.copy2(os.path.join(REL, "ValorantClipper.exe"), dist)
    copy_tree(os.path.join(REL, "data", "libobs"), os.path.join(dist, "data", "libobs"))
    os.makedirs(os.path.join(dist, "obs-plugins", "64bit"))
    for name in PLUGINS:
        shutil.copy2(os.path.join(REL, "obs-plugins", "64bit", name + ".dll"), os.path.join(dist, "obs-plugins", "64bit"))
        data = os.path.join(REL, "data", "obs-plugins", name)
        if os.path.isdir(data):
            copy_tree(data, os.path.join(dist, "data", "obs-plugins", name))

    # The window (WinUI 3, Native AOT)
    run(["dotnet", "publish", "-c", "Release", "-p:Platform=x64", "-o", os.path.join(dist, "ui")], os.path.join(ROOT, "ui"), env)
    for f in os.listdir(os.path.join(dist, "ui")):
        if f.endswith(".pdb"):
            os.remove(os.path.join(dist, "ui", f))

    for f in ("ffmpeg.exe", "icon.ico", "client_secret.json"):
        src = os.path.join(VENDOR, f)
        if os.path.exists(src):
            shutil.copy2(src, dist)
        else:
            print(f"note: vendor/{f} missing, YouTube upload won't work in this build")
    embed_icon(os.path.join(dist, "ValorantClipper.exe"), os.path.join(VENDOR, "icon.ico"))

    size = sum(os.path.getsize(os.path.join(d, f)) for d, _, fs in os.walk(dist) for f in fs)
    print(f"\nbuilt {dist} ({size / 2**20:.0f} MB)")


if __name__ == "__main__":
    main()
