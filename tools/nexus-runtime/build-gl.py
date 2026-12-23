"""Cross-build Mesa's OpenGL for the host's GPU: EGL, GBM and the virgl driver.

The same pinned source as build-mesa.py, against Debian's glibc rather than musl,
because the programs that want it -- games, and Steam -- were built for glibc.
virgl turns OpenGL into command streams for /dev/dri/renderD128 and compiles no
shader itself, so there is no LLVM in it: Debian's own Mesa needs one of a hundred
megabytes, which is more than a file on this system may be.
"""
import importlib.util
from pathlib import Path
import subprocess
import sys
import tarfile

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("build_mesa", HERE / "build-mesa.py")
mesa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mesa)

STRIP = "C:/Program Files/LLVM/bin/llvm-strip.exe"
LIBDRM = "libdrm-2.4.120"
LIBDRM_SHA256 = "3bf55363f76c7250946441ab51d3a6cc0ae518055c0ff017324ab76cdefb327a"

# Zig's name for the target, Meson's for the processor, and Debian's for where
# its libraries go.
WIDTHS = {
    "x86_64": ("x86_64-linux-gnu.2.36", "x86_64", "x86_64", "x86_64-linux-gnu"),
    "i386": ("x86-linux-gnu.2.36", "x86", "i686", "i386-linux-gnu"),
}

LINK = ["-Wl,--undefined-version", "-Wl,--build-id=sha1", "-Wl,-z,nodelete"]

# What is built, and what a program asks for it by.
LIBRARIES = {
    "src/egl/libEGL.so.1.0.0": "libEGL.so.1",
    "src/gbm/libgbm.so.1.0.0": "libgbm.so.1",
    "src/mapi/es2api/libGLESv2.so.2.0.0": "libGLESv2.so.2",
    "src/mapi/shared-glapi/libglapi.so.0.0.0": "libglapi.so.0",
    f"subprojects/{LIBDRM}/libdrm.so.2.4.0": "libdrm.so.2",
    "src/gallium/targets/dri/virtio_gpu_dri.so": "virtio_gpu_dri.so",
}


def libdrm():
    """libdrm as a subproject of Mesa's, which is how it is found with no
    pkg-config on the machine that builds."""
    archive = mesa.WORK / f"{LIBDRM}.tar.xz"
    mesa.fetch(f"https://dri.freedesktop.org/libdrm/{LIBDRM}.tar.xz", archive, LIBDRM_SHA256)
    projects = mesa.SOURCE / "subprojects"
    if not (projects / LIBDRM).exists():
        with tarfile.open(archive) as package:
            package.extractall(projects, filter="data")
    mesa.write_if_changed(projects / "libdrm.wrap", f"""[wrap-file]
directory = {LIBDRM}

[provide]
libdrm = ext_libdrm
""")


def build(python, env, width):
    target, family, cpu, triplet = WIDTHS[width]
    zig = mesa.ZIG.as_posix()
    ar = (HERE / "mesa-ar.py").as_posix()
    # Baseline: no AVX, which this kernel does not save between threads.
    cross = mesa.WORK / f"cross-gl-{width}.ini"
    mesa.write_if_changed(cross, f"""[binaries]
c = ['{zig}', 'cc', '-target', '{target}', '-mcpu=baseline']
cpp = ['{zig}', 'c++', '-target', '{target}', '-mcpu=baseline']
ar = ['{python.as_posix()}', '{ar}']
python3 = '{python.as_posix()}'
strip = 'C:/Program Files/LLVM/bin/llvm-strip.exe'
nm = 'C:/Program Files/LLVM/bin/llvm-nm.exe'
[host_machine]
system = 'linux'
cpu_family = '{family}'
cpu = '{cpu}'
endian = 'little'
[properties]
needs_exe_wrapper = true
[built-in options]
# The driver's list of exports names the drivers that are not in this build. Mesa
# reads its own build ID to name its cache, and takes for granted that there is
# one; Meson's own test for the flag fails with Zig, over another flag. And
# nothing Zig links into a library runs what it asked for with atexit when it is
# unloaded, so it would run at the program's end, from memory that has gone: once
# loaded, these stay.
c_link_args = {LINK}
cpp_link_args = {LINK}
""")
    native = mesa.WORK / "native-gl.ini"
    mesa.write_if_changed(native, f"""[binaries]
c = ['{zig}', 'cc']
cpp = ['{zig}', 'c++']
ar = ['{python.as_posix()}', '{ar}']
python3 = '{python.as_posix()}'
nm = 'C:/Program Files/LLVM/bin/llvm-nm.exe'
""")
    out = mesa.WORK / f"out-gl-{width}"
    meson = [str(python), "-m", "mesonbuild.mesonmain"]
    # Meson reads the cross file once; a changed one means a fresh start.
    settings, used = cross.read_text(encoding="utf-8"), out / "nexus-cross.ini"
    fresh = not used.exists() or used.read_text(encoding="utf-8") != settings
    if fresh:
        subprocess.run(meson + [
            "setup", *(["--wipe"] if (out / "build.ninja").exists() else []),
            str(out), str(mesa.SOURCE), "--cross-file", str(cross),
            "--native-file", str(native), "--buildtype=release", "--wrap-mode=nodownload",
            # Where it looks on the machine it runs on. Not --prefix: a build on
            # Windows takes only a Windows path for that.
            f"-Ddri-drivers-path=/usr/lib/{triplet}/dri",
            f"-Ddri-search-path=/usr/lib/{triplet}/dri",
            f"-Dgbm-backends-path=/usr/lib/{triplet}/gbm",
            "-Dplatforms=[]", "-Dgallium-drivers=virgl", "-Dvulkan-drivers=[]",
            "-Dllvm=disabled", "-Ddraw-use-llvm=false", "-Dosmesa=false",
            "-Degl=enabled", "-Dgbm=enabled", "-Dgles1=disabled", "-Dgles2=enabled",
            "-Dopengl=true", "-Dshared-glapi=enabled", "-Dglx=disabled", "-Dglvnd=false",
            "-Ddri3=disabled", "-Dexpat=disabled", "-Dxmlconfig=disabled",
            "-Dzlib=disabled", "-Dzstd=disabled", "-Dshader-cache=disabled",
            "-Dvalgrind=disabled", "-Dlibunwind=disabled", "-Dlmsensors=disabled",
            "-Dbuild-tests=false",
            "-Dlibdrm:intel=disabled", "-Dlibdrm:radeon=disabled", "-Dlibdrm:amdgpu=disabled",
            "-Dlibdrm:nouveau=disabled", "-Dlibdrm:vmwgfx=disabled", "-Dlibdrm:tests=false",
            "-Dlibdrm:man-pages=disabled", "-Dlibdrm:valgrind=disabled",
            "-Dlibdrm:cairo-tests=disabled", "-Dlibdrm:default_library=shared",
        ], env=env, check=True)
        used.write_text(settings, encoding="utf-8")
    subprocess.run(meson + ["compile", "-C", str(out), "-j", "8"], env=env, check=True)
    return out


# On Windows QEMU's OpenGL is ANGLE's, an OpenGL *ES*, and two things desktop
# OpenGL 3.0 has are missing from it. Mesa will not call a driver 3.0 without
# them, however much of 4.x the rest of it does. So the driver does the one
# itself, and offers the other with a difference:
#
# - Conditional rendering is a draw that is skipped when a query counted nothing.
#   The driver has the query's answer already; it need only look before drawing.
# - An OpenGL ES host always converts what is written to an sRGB target, which is
#   what desktop OpenGL does while GL_FRAMEBUFFER_SRGB is on. A program that turns
#   that off and draws to an sRGB texture gets the conversion all the same.
#
# And the host says which shading language *it* has, 3.10 ES, which Mesa reads as
# a desktop version just short of 3.30. The driver never sends the host a
# program's GLSL, only instructions, and what 3.30 has that 1.50 did not is all
# in an ES 3.1 host.
VIRGL = {
    "virgl_screen.c": [
        ("      return vscreen->caps.caps.v1.glsl_level;\n   case PIPE_CAP_QUADS_FOLLOW",
         "      /* NexusOS: 310 is an OpenGL ES host's, and does for 330. */\n"
         "      if ((vscreen->caps.caps.v2.capability_bits & VIRGL_CAP_HOST_IS_GLES) &&\n"
         "          vscreen->caps.caps.v1.glsl_level == 310)\n"
         "         return 330;\n"
         "      return vscreen->caps.caps.v1.glsl_level;\n   case PIPE_CAP_QUADS_FOLLOW"),
        ("      return vscreen->caps.caps.v1.bset.conditional_render;",
         "      return 1; /* NexusOS: the driver's own where the host has none. */"),
        ("            (vscreen->caps.caps.v2.host_feature_check_version < 1);\n   case PIPE_CAP_SHAREABLE_SHADERS:",
         "            /* NexusOS: always on, on an OpenGL ES host. */\n"
         "            (vscreen->caps.caps.v2.capability_bits & VIRGL_CAP_HOST_IS_GLES) ||\n"
         "            (vscreen->caps.caps.v2.host_feature_check_version < 1);\n   case PIPE_CAP_SHAREABLE_SHADERS:"),
    ],
    "virgl_context.h": [
        ("   uint32_t num_draws, num_compute;\n",
         "   uint32_t num_draws, num_compute;\n\n"
         "   /* NexusOS: the condition draws are under, when the host has none. */\n"
         "   struct pipe_query *condition;\n"
         "   bool condition_inverted, condition_waits;\n"),
        ("void virgl_init_query_functions(struct virgl_context *vctx);",
         "void virgl_init_query_functions(struct virgl_context *vctx);\n"
         "bool virgl_skips(struct virgl_context *vctx);"),
    ],
    "virgl_query.c": [
        ("   uint32_t handle = 0;\n   if (q)\n",
         "   uint32_t handle = 0;\n"
         "   if (!virgl_screen(ctx->screen)->caps.caps.v1.bset.conditional_render) {\n"
         "      vctx->condition = q;\n"
         "      vctx->condition_inverted = condition;\n"
         "      vctx->condition_waits = mode != PIPE_RENDER_COND_NO_WAIT &&\n"
         "                              mode != PIPE_RENDER_COND_BY_REGION_NO_WAIT;\n"
         "      return;\n"
         "   }\n   if (q)\n"),
        ("void virgl_init_query_functions(struct virgl_context *vctx)\n{",
         "/* NexusOS: whether the condition says not to draw. An answer that is not\n"
         " * there yet, when nobody asked for it to be waited for, means drawing. */\n"
         "bool virgl_skips(struct virgl_context *vctx)\n{\n"
         "   union pipe_query_result result = {0};\n"
         "   if (!vctx->condition ||\n"
         "       !vctx->base.get_query_result(&vctx->base, vctx->condition,\n"
         "                                    vctx->condition_waits, &result))\n"
         "      return false;\n"
         "   return !result.u64 != vctx->condition_inverted;\n}\n\n"
         "void virgl_init_query_functions(struct virgl_context *vctx)\n{"),
    ],
    "virgl_context.c": [
        ("   if (!indirect && (!draws[0].count || !dinfo->instance_count))\n      return;\n",
         "   if (!indirect && (!draws[0].count || !dinfo->instance_count))\n      return;\n"
         "   if (virgl_skips(virgl_context(ctx)))\n      return;\n"),
        ("                                double depth, unsigned stencil)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n",
         "                                double depth, unsigned stencil)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n"
         "   if (virgl_skips(vctx))\n      return;\n"),
        ("                      const struct pipe_blit_info *blit)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n",
         "                      const struct pipe_blit_info *blit)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n"
         "   if (blit->render_condition_enable && virgl_skips(vctx))\n      return;\n"),
        ("                              const struct pipe_grid_info *info)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n",
         "                              const struct pipe_grid_info *info)\n{\n"
         "   struct virgl_context *vctx = virgl_context(ctx);\n"
         "   if (virgl_skips(vctx))\n      return;\n"),
    ],
}


def patch():
    """Mesa's virgl driver, for a host that offers OpenGL ES."""
    for name, changes in VIRGL.items():
        path = mesa.SOURCE / "src/gallium/drivers/virgl" / name
        text = path.read_text(encoding="utf-8")
        for old, new in changes:
            if new in text:
                continue
            if text.count(old) != 1:
                raise ValueError(f"unexpected upstream {name}")
            text = text.replace(old, new)
        mesa.write_if_changed(path, text)


def stage(out, width):
    """The libraries without their symbols, and a program that uses them."""
    runtime = mesa.REPO / "build/runtime/gl" / width
    runtime.mkdir(parents=True, exist_ok=True)
    for built, name in LIBRARIES.items():
        subprocess.run([STRIP, "--strip-unneeded", "-o", str(runtime / name), str(out / built)], check=True)
    subprocess.run([
        str(mesa.ZIG), "cc", "-target", WIDTHS[width][0], "-mcpu=baseline", "-O2",
        "-I", str(mesa.SOURCE / "include"), "-I", str(mesa.SOURCE / "src/gbm/main"),
        str(HERE / "gl.c"), str(runtime / "libEGL.so.1"), str(runtime / "libgbm.so.1"),
        "-o", str(runtime / "gl-probe"),
    ], check=True)
    return runtime


def main():
    python, env = mesa.prepare()
    libdrm()
    patch()
    for width in sys.argv[1:] or ["x86_64"]:
        print(f"OpenGL for the GPU, {width}: {stage(build(python, env, width), width)}")
    notices = mesa.SOURCE / "subprojects" / LIBDRM / "xf86drm.c"
    mesa.runtime_notices()
    # libdrm's licence is at the head of each of its files.
    text = notices.read_text(encoding="utf-8")
    mesa.write_if_changed(mesa.REPO / "build/runtime/gl/libdrm-notice.txt", text[:text.index("*/") + 2] + "\n")


if __name__ == "__main__":
    main()
