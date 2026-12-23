/* Real OpenGL on the host's GPU: Mesa's EGL, GBM and virgl driver over
 * /dev/dri/renderD128. It draws with GLSL into a framebuffer of its own, with
 * depth and with anti-aliasing, reads the pixels back, and checks them. */
#define _GNU_SOURCE
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GL/gl.h>
#include <GL/glext.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define SIDE 256

static void fail(const char *step) {
    printf("gl-probe: FAIL %s (egl %#x)\n", step, (unsigned)eglGetError());
    fflush(stdout);
    exit(1);
}

#define FUNCTIONS(X) \
    X(PFNGLGETSTRINGPROC_, GetString) X(PFNGLGETERRORPROC_, GetError) \
    X(PFNGLGETINTEGERVPROC_, GetIntegerv) X(PFNGLVIEWPORTPROC_, Viewport) \
    X(PFNGLCLEARCOLORPROC_, ClearColor) X(PFNGLCLEARPROC_, Clear) \
    X(PFNGLENABLEPROC_, Enable) X(PFNGLENABLEPROC_, Disable) X(PFNGLDRAWARRAYSPROC_, DrawArrays) \
    X(PFNGLREADPIXELSPROC_, ReadPixels) X(PFNGLFINISHPROC_, Finish) \
    X(PFNGLCREATESHADERPROC, CreateShader) X(PFNGLSHADERSOURCEPROC, ShaderSource) \
    X(PFNGLCOMPILESHADERPROC, CompileShader) X(PFNGLGETSHADERIVPROC, GetShaderiv) \
    X(PFNGLGETSHADERINFOLOGPROC, GetShaderInfoLog) X(PFNGLCREATEPROGRAMPROC, CreateProgram) \
    X(PFNGLATTACHSHADERPROC, AttachShader) X(PFNGLLINKPROGRAMPROC, LinkProgram) \
    X(PFNGLGETPROGRAMIVPROC, GetProgramiv) X(PFNGLUSEPROGRAMPROC, UseProgram) \
    X(PFNGLGETUNIFORMLOCATIONPROC, GetUniformLocation) X(PFNGLUNIFORM1FPROC, Uniform1f) \
    X(PFNGLUNIFORM4FPROC, Uniform4f) X(PFNGLGENVERTEXARRAYSPROC, GenVertexArrays) \
    X(PFNGLBINDVERTEXARRAYPROC, BindVertexArray) X(PFNGLGENBUFFERSPROC, GenBuffers) \
    X(PFNGLBINDBUFFERPROC, BindBuffer) X(PFNGLBUFFERDATAPROC, BufferData) \
    X(PFNGLVERTEXATTRIBPOINTERPROC, VertexAttribPointer) \
    X(PFNGLENABLEVERTEXATTRIBARRAYPROC, EnableVertexAttribArray) \
    X(PFNGLGENFRAMEBUFFERSPROC, GenFramebuffers) X(PFNGLBINDFRAMEBUFFERPROC, BindFramebuffer) \
    X(PFNGLGENRENDERBUFFERSPROC, GenRenderbuffers) \
    X(PFNGLBINDRENDERBUFFERPROC, BindRenderbuffer) \
    X(PFNGLRENDERBUFFERSTORAGEMULTISAMPLEPROC, RenderbufferStorageMultisample) \
    X(PFNGLFRAMEBUFFERRENDERBUFFERPROC, FramebufferRenderbuffer) \
    X(PFNGLCHECKFRAMEBUFFERSTATUSPROC, CheckFramebufferStatus) \
    X(PFNGLBLITFRAMEBUFFERPROC, BlitFramebuffer) X(PFNGLGENQUERIESPROC, GenQueries) \
    X(PFNGLBEGINQUERYPROC, BeginQuery) X(PFNGLENDQUERYPROC, EndQuery) \
    X(PFNGLGETQUERYOBJECTUIVPROC, GetQueryObjectuiv) \
    X(PFNGLBEGINCONDITIONALRENDERPROC, BeginConditionalRender) \
    X(PFNGLENDCONDITIONALRENDERPROC, EndConditionalRender)

typedef const GLubyte *(*PFNGLGETSTRINGPROC_)(GLenum);
typedef GLenum (*PFNGLGETERRORPROC_)(void);
typedef void (*PFNGLGETINTEGERVPROC_)(GLenum, GLint *);
typedef void (*PFNGLVIEWPORTPROC_)(GLint, GLint, GLsizei, GLsizei);
typedef void (*PFNGLCLEARCOLORPROC_)(GLfloat, GLfloat, GLfloat, GLfloat);
typedef void (*PFNGLCLEARPROC_)(GLbitfield);
typedef void (*PFNGLENABLEPROC_)(GLenum);
typedef void (*PFNGLDRAWARRAYSPROC_)(GLenum, GLint, GLsizei);
typedef void (*PFNGLREADPIXELSPROC_)(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, void *);
typedef void (*PFNGLFINISHPROC_)(void);

#define DECLARE(type, name) static type p##name;
FUNCTIONS(DECLARE)

static GLuint shader(GLenum kind, const char *source) {
    GLuint object = pCreateShader(kind);
    pShaderSource(object, 1, &source, NULL);
    pCompileShader(object);
    GLint compiled = 0;
    pGetShaderiv(object, GL_COMPILE_STATUS, &compiled);
    if (!compiled) {
        char log[1024];
        pGetShaderInfoLog(object, sizeof(log), NULL, log);
        puts(log);
        fail("GLSL compilation");
    }
    return object;
}

static GLuint framebuffer(int samples, GLenum format) {
    GLuint buffers[2], frame;
    pGenRenderbuffers(2, buffers);
    pGenFramebuffers(1, &frame);
    pBindFramebuffer(GL_FRAMEBUFFER, frame);
    pBindRenderbuffer(GL_RENDERBUFFER, buffers[0]);
    pRenderbufferStorageMultisample(GL_RENDERBUFFER, samples, format, SIDE, SIDE);
    pFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, buffers[0]);
    pBindRenderbuffer(GL_RENDERBUFFER, buffers[1]);
    pRenderbufferStorageMultisample(GL_RENDERBUFFER, samples, GL_DEPTH24_STENCIL8, SIDE, SIDE);
    pFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_STENCIL_ATTACHMENT, GL_RENDERBUFFER, buffers[1]);
    if (pCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) fail("framebuffer");
    return frame;
}

static unsigned char pixels[SIDE * SIDE * 4];
static GLint colour, depth;

/* Near orange first, then a larger blue one behind it: depth has to keep the
 * orange, and the diagonal of each is an edge between two colours. */
static void scene(void) {
    pViewport(0, 0, SIDE, SIDE);
    pClearColor(0.0f, 0.25f, 0.0f, 1.0f);
    pClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    pUniform1f(depth, -0.5f);
    pUniform4f(colour, 1.0f, 0.5f, 0.0f, 1.0f);
    pDrawArrays(GL_TRIANGLES, 0, 3);
    pUniform1f(depth, 0.5f);
    pUniform4f(colour, 0.0f, 0.0f, 1.0f, 1.0f);
    pDrawArrays(GL_TRIANGLES, 3, 3);
}

static int near_to(const unsigned char *at, int red, int green, int blue) {
    return abs(at[0] - red) <= 3 && abs(at[1] - green) <= 3 && abs(at[2] - blue) <= 3;
}

/* Count the pixels of the near triangle that pass at a depth, then turn
 * everything white if there were any. */
static unsigned counted(GLuint query, float at) {
    pUniform1f(depth, at);
    pBeginQuery(GL_SAMPLES_PASSED, query);
    pDrawArrays(GL_TRIANGLES, 0, 3);
    pEndQuery(GL_SAMPLES_PASSED);
    pClearColor(1.0f, 1.0f, 1.0f, 1.0f);
    pBeginConditionalRender(query, GL_QUERY_WAIT);
    pClear(GL_COLOR_BUFFER_BIT);
    pEndConditionalRender();
    GLuint samples = 0;
    pGetQueryObjectuiv(query, GL_QUERY_RESULT, &samples);
    pReadPixels(0, 0, SIDE, SIDE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    return samples;
}

/* How many pixels are none of the scene's three colours: what an edge leaves
 * when it is anti-aliased, and nothing when it is not. */
static int blended(void) {
    int count = 0;
    for (int at = 0; at < SIDE * SIDE; at++) {
        const unsigned char *pixel = pixels + at * 4;
        count += !near_to(pixel, 0, 64, 0) && !near_to(pixel, 255, 128, 0) && !near_to(pixel, 0, 0, 255);
    }
    return count;
}

int main(void) {
    int node = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
    if (node < 0) fail("open the render node");
    struct gbm_device *device = gbm_create_device(node);
    if (!device) fail("gbm_create_device");
    PFNEGLGETPLATFORMDISPLAYEXTPROC display_of =
        (PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");
    if (!display_of) fail("eglGetPlatformDisplayEXT");
    EGLDisplay display = display_of(EGL_PLATFORM_GBM_KHR, device, NULL);
    EGLint major, minor;
    if (!eglInitialize(display, &major, &minor)) fail("eglInitialize");
    printf("gl-probe: EGL %d.%d, %s\n", major, minor, eglQueryString(display, EGL_VENDOR));
    if (!eglBindAPI(EGL_OPENGL_API)) fail("eglBindAPI");
    const EGLint wanted[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 3,
                             EGL_CONTEXT_OPENGL_PROFILE_MASK, EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT, EGL_NONE};
    EGLContext context = eglCreateContext(display, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, wanted);
    if (context == EGL_NO_CONTEXT) fail("an OpenGL 3.3 core context");
    if (!eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context)) fail("eglMakeCurrent");
#define LOAD(type, name) if (!(p##name = (type)eglGetProcAddress("gl" #name))) fail("gl" #name);
    FUNCTIONS(LOAD)

    const char *renderer = (const char *)pGetString(GL_RENDERER);
    printf("gl-probe: renderer=%s\n", renderer);
    printf("gl-probe: version=%s\n", pGetString(GL_VERSION));
    fflush(stdout);
    if (!renderer || !strstr(renderer, "virgl")) fail("the renderer is not the GPU's");

    GLuint program = pCreateProgram();
    pAttachShader(program, shader(GL_VERTEX_SHADER,
        "#version 330 core\nlayout(location = 0) in vec2 at; uniform float depth;\n"
        "void main() { gl_Position = vec4(at, depth, 1.0); }\n"));
    pAttachShader(program, shader(GL_FRAGMENT_SHADER,
        "#version 330 core\nuniform vec4 colour; out vec4 result;\nvoid main() { result = colour; }\n"));
    pLinkProgram(program);
    GLint linked = 0;
    pGetProgramiv(program, GL_LINK_STATUS, &linked);
    if (!linked) fail("GLSL linking");
    pUseProgram(program);
    colour = pGetUniformLocation(program, "colour");
    depth = pGetUniformLocation(program, "depth");

    static const float corners[] = {-0.5f, -0.6f, 0.5f, -0.6f, 0.1f, 0.5f,
                                    -0.9f, -0.8f, 0.9f, -0.8f, -0.1f, 0.9f};
    GLuint array, buffer;
    pGenVertexArrays(1, &array);
    pBindVertexArray(array);
    pGenBuffers(1, &buffer);
    pBindBuffer(GL_ARRAY_BUFFER, buffer);
    pBufferData(GL_ARRAY_BUFFER, sizeof(corners), corners, GL_STATIC_DRAW);
    pVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
    pEnableVertexAttribArray(0);
    pEnable(GL_DEPTH_TEST);

    GLuint plain = framebuffer(0, GL_RGBA8);
    scene();
    pReadPixels(0, 0, SIDE, SIDE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    if (!near_to(pixels, 0, 64, 0)) fail("the background");
    if (!near_to(pixels + (SIDE / 2 * SIDE + SIDE / 2) * 4, 255, 128, 0)) fail("the near triangle");
    if (!near_to(pixels + (SIDE * 3 / 20 * SIDE + SIDE / 2) * 4, 0, 0, 255)) fail("the far triangle");
    int without = blended();
    if (pGetError() != GL_NO_ERROR) fail("a GL error");
    puts("gl-probe: PASS GLSL triangles with depth, drawn by the host's GPU");
    fflush(stdout);

    GLuint queries[2];
    pGenQueries(2, queries);
    if (counted(queries[0], 0.0f) != 0 || !near_to(pixels, 0, 64, 0)) fail("a draw behind another");
    unsigned samples = counted(queries[1], -0.9f);
    printf("gl-probe: a visible draw counted %u samples\n", samples);
    /* Not how many there must be: an OpenGL ES host says only that there were. */
    if (samples == 0 || !near_to(pixels, 255, 255, 255)) fail("a draw in front of another");
    puts("gl-probe: PASS occlusion queries, and draws that depend on them");
    fflush(stdout);

    pBindFramebuffer(GL_FRAMEBUFFER, framebuffer(0, GL_SRGB8_ALPHA8));
    pEnable(GL_FRAMEBUFFER_SRGB);
    pClearColor(0.5f, 0.0f, 1.0f, 1.0f);
    pClear(GL_COLOR_BUFFER_BIT);
    pReadPixels(0, 0, SIDE, SIDE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    if (!near_to(pixels, 188, 0, 255) || pGetError() != GL_NO_ERROR) fail("an sRGB target");
    puts("gl-probe: PASS sRGB targets");
    fflush(stdout);
    pDisable(GL_FRAMEBUFFER_SRGB);

    /* One point in, a square out, which only a geometry shader does. */
    GLuint square = pCreateProgram();
    pAttachShader(square, shader(GL_VERTEX_SHADER, "#version 330 core\nvoid main() {}\n"));
    pAttachShader(square, shader(GL_GEOMETRY_SHADER,
        "#version 330 core\nlayout(points) in; layout(triangle_strip, max_vertices = 4) out;\n"
        "out vec2 place;\nvoid main() { for (int i = 0; i < 4; i++) {\n"
        "  place = vec2(i & 1, i >> 1); gl_Position = vec4(place - 0.5, 0.0, 1.0); EmitVertex(); } }\n"));
    pAttachShader(square, shader(GL_FRAGMENT_SHADER,
        "#version 330 core\nin vec2 place; out vec4 result;\n"
        "void main() { result = vec4(place, 1.0, 1.0); }\n"));
    pLinkProgram(square);
    pGetProgramiv(square, GL_LINK_STATUS, &linked);
    if (!linked) fail("linking a geometry shader");
    pUseProgram(square);
    pBindFramebuffer(GL_FRAMEBUFFER, plain);
    pClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
    pDrawArrays(GL_POINTS, 0, 1);
    pReadPixels(0, 0, SIDE, SIDE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    if (!near_to(pixels + (SIDE / 2 * SIDE + SIDE / 2) * 4, 128, 128, 255) || !near_to(pixels, 128, 0, 255) ||
        pGetError() != GL_NO_ERROR) fail("a geometry shader");
    puts("gl-probe: PASS a geometry shader");
    fflush(stdout);
    pUseProgram(program);

    GLint most = 0;
    pGetIntegerv(GL_MAX_SAMPLES, &most);
    if (most < 4) fail("GL_MAX_SAMPLES");
    GLuint smooth = framebuffer(4, GL_RGBA8);
    pEnable(GL_MULTISAMPLE);
    scene();
    pBindFramebuffer(GL_READ_FRAMEBUFFER, smooth);
    pBindFramebuffer(GL_DRAW_FRAMEBUFFER, plain);
    pBlitFramebuffer(0, 0, SIDE, SIDE, 0, 0, SIDE, SIDE, GL_COLOR_BUFFER_BIT, GL_NEAREST);
    pBindFramebuffer(GL_FRAMEBUFFER, plain);
    pReadPixels(0, 0, SIDE, SIDE, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    int with = blended();
    printf("gl-probe: %d edge pixels blended without anti-aliasing, %d with 4x of at most %dx\n",
           without, with, (int)most);
    if (without != 0 || with < SIDE || pGetError() != GL_NO_ERROR) fail("4x anti-aliasing");
    puts("gl-probe: PASS 4x multisample anti-aliasing");
    fflush(stdout);

    struct timespec from, to;
    clock_gettime(CLOCK_MONOTONIC, &from);
    for (int frame = 0; frame < 60; frame++) {
        scene();
        pFinish();
    }
    clock_gettime(CLOCK_MONOTONIC, &to);
    long took = (to.tv_sec - from.tv_sec) * 1000 + (to.tv_nsec - from.tv_nsec) / 1000000;
    printf("gl-probe: 60 frames in %ld ms\n", took);
    eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(display, context);
    eglTerminate(display);
    gbm_device_destroy(device);
    puts("gl-probe: PASS real OpenGL on the host's GPU");
    return 0;
}
