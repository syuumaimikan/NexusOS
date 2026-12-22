#![cfg_attr(not(test), no_std)]
//! Command streams for the host's GPU, in virgl's protocol.
//!
//! # What this is
//!
//! A program on NexusOS draws on the GPU by handing the kernel a command
//! stream, which the kernel passes to the host's virglrenderer (see
//! `nexus_user::gpu3d`). The stream is a sequence of 32-bit words in the
//! Gallium-shaped protocol virgl speaks: create a state object, bind it, set
//! the framebuffer, draw. This crate writes those words. It knows the layout
//! of each command and nothing about the kernel, so it can be tested on the
//! development machine against the layouts themselves.
//!
//! # What this is not
//!
//! It is not OpenGL or Vulkan. It is the layer one of those would be built on:
//! the same layer Mesa's virgl driver writes on Linux. Shaders are TGSI text,
//! which the host compiles for its own GPU.
//!
//! The GPU that runs these is the *host's*. This is paravirtual 3D, not a
//! driver for the physical card.

extern crate alloc;

pub mod math;

#[cfg(test)]
mod tests;

use alloc::vec::Vec;

/// The commands this crate writes, as virgl numbers them.
pub mod command {
    pub const CREATE_OBJECT: u32 = 1;
    pub const BIND_OBJECT: u32 = 2;
    pub const DESTROY_OBJECT: u32 = 3;
    pub const SET_VIEWPORT_STATE: u32 = 4;
    pub const SET_FRAMEBUFFER_STATE: u32 = 5;
    pub const SET_VERTEX_BUFFERS: u32 = 6;
    pub const CLEAR: u32 = 7;
    pub const DRAW_VBO: u32 = 8;
    pub const RESOURCE_INLINE_WRITE: u32 = 9;
    pub const SET_SAMPLER_VIEWS: u32 = 10;
    pub const SET_CONSTANT_BUFFER: u32 = 12;
    pub const BIND_SAMPLER_STATES: u32 = 18;
    pub const BIND_SHADER: u32 = 31;
}

/// The kinds of state object.
pub mod object {
    pub const BLEND: u32 = 1;
    pub const RASTERIZER: u32 = 2;
    pub const DSA: u32 = 3;
    pub const SHADER: u32 = 4;
    pub const VERTEX_ELEMENTS: u32 = 5;
    pub const SAMPLER_VIEW: u32 = 6;
    pub const SAMPLER_STATE: u32 = 7;
    pub const SURFACE: u32 = 8;
}

/// Shader stages.
pub mod stage {
    pub const VERTEX: u32 = 0;
    pub const FRAGMENT: u32 = 1;
}

/// Formats, as virgl numbers them. The same numbers `nexus_user::gpu3d` uses.
pub mod format {
    pub const B8G8R8A8_UNORM: u32 = 1;
    pub const B8G8R8X8_UNORM: u32 = 2;
    /// Depth in the top 24 bits, stencil in the bottom 8: GL's
    /// DEPTH24_STENCIL8, which every host virglrenderer has, GLES ones
    /// (ANGLE) included. Z24_UNORM_S8_UINT (19) is the other way round and a
    /// GLES host refuses it.
    pub const S8_UINT_Z24_UNORM: u32 = 20;
    pub const R32G32B32A32_FLOAT: u32 = 31;
}

/// Which way round a triangle has to be to be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cull {
    /// Draw both sides.
    None,
    /// Drop triangles facing away.
    Back,
}

/// One command word: the command, the kind of object, and how many words
/// follow.
#[must_use]
pub const fn header(command: u32, object: u32, length: u32) -> u32 {
    command | (object << 8) | (length << 16)
}

/// A command stream being written.
#[derive(Debug, Default, Clone)]
pub struct Commands {
    words: Vec<u32>,
}

impl Commands {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What has been written so far, ready for `nexus_user::gpu3d::submit`.
    #[must_use]
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// Start again, keeping the allocation.
    pub fn reset(&mut self) {
        self.words.clear();
    }

    fn put(&mut self, command: u32, object: u32, payload: &[u32]) {
        self.words
            .push(header(command, object, payload.len() as u32));
        self.words.extend_from_slice(payload);
    }

    /// A surface over a resource: what the framebuffer is made of.
    pub fn create_surface(&mut self, handle: u32, resource: u32, format: u32) {
        self.put(
            command::CREATE_OBJECT,
            object::SURFACE,
            &[handle, resource, format, 0, 0],
        );
    }

    /// Draw into these colour surfaces, with this depth surface.
    pub fn set_framebuffer(&mut self, colour: &[u32], depth: Option<u32>) {
        let mut payload = Vec::with_capacity(2 + colour.len());
        payload.push(colour.len() as u32);
        payload.push(depth.unwrap_or(0));
        payload.extend_from_slice(colour);
        self.put(command::SET_FRAMEBUFFER_STATE, 0, &payload);
    }

    /// Map clip space onto a `width` by `height` target.
    ///
    /// `top_first` puts clip space's top at the first row of memory, which is
    /// what a window surface wants. The host's GL keeps its first row at the
    /// bottom, so without it a picture read back into a window is upside down.
    pub fn set_viewport(&mut self, width: u32, height: u32, top_first: bool) {
        self.set_viewport_area(0, 0, width, height, top_first);
    }

    /// Map clip space onto part of the target: `width` by `height` pixels
    /// starting at column `x` and row `y`, rows counted from the first in
    /// memory when `top_first` is set. A window uses this to leave the strip
    /// the compositor's title bar covers out of the picture.
    pub fn set_viewport_area(&mut self, x: u32, y: u32, width: u32, height: u32, top_first: bool) {
        let half_width = width as f32 / 2.0;
        let half_height = height as f32 / 2.0;
        let scale_y = if top_first { -half_height } else { half_height };
        self.put(
            command::SET_VIEWPORT_STATE,
            0,
            &[
                0,
                half_width.to_bits(),
                scale_y.to_bits(),
                0.5f32.to_bits(),
                (x as f32 + half_width).to_bits(),
                (y as f32 + half_height).to_bits(),
                0.5f32.to_bits(),
            ],
        );
    }

    /// Fill the colour surfaces, and the depth surface if `depth` is given.
    pub fn clear(&mut self, colour: [f32; 4], depth: Option<f64>) {
        const COLOUR: u32 = 1 << 2;
        const DEPTH: u32 = 1 << 0;
        let buffers = COLOUR | if depth.is_some() { DEPTH } else { 0 };
        let depth = depth.unwrap_or(1.0).to_bits();
        self.put(
            command::CLEAR,
            0,
            &[
                buffers,
                colour[0].to_bits(),
                colour[1].to_bits(),
                colour[2].to_bits(),
                colour[3].to_bits(),
                depth as u32,
                (depth >> 32) as u32,
                0,
            ],
        );
    }

    /// Blending off, every channel written.
    pub fn create_opaque_blend(&mut self, handle: u32) {
        let mut payload = [0u32; 11];
        payload[0] = handle;
        for target in &mut payload[3..] {
            *target = 0xf << 27;
        }
        self.put(command::CREATE_OBJECT, object::BLEND, &payload);
    }

    /// Source over destination, for colours already multiplied by their
    /// alpha. Premultiplied, because then one draw can carry several layers:
    /// a window's edge ring lies over its contents, and both go out as one
    /// colour and one alpha.
    pub fn create_premultiplied_blend(&mut self, handle: u32) {
        const ENABLE: u32 = 1;
        const ONE: u32 = 1;
        const INV_SRC_ALPHA: u32 = 0x13;
        let mut payload = [0u32; 11];
        payload[0] = handle;
        for target in &mut payload[3..] {
            *target = ENABLE
                | (ONE << 4)
                | (INV_SRC_ALPHA << 9)
                | (ONE << 17)
                | (INV_SRC_ALPHA << 22)
                | (0xf << 27);
        }
        self.put(command::CREATE_OBJECT, object::BLEND, &payload);
    }

    /// A 2D texture as a shader reads it, channels as they are stored.
    pub fn create_sampler_view(&mut self, handle: u32, resource: u32, format: u32) {
        const TEXTURE_2D: u32 = 2;
        // Red from red, green from green, blue from blue, alpha from alpha.
        const IDENTITY: u32 = (1 << 3) | (2 << 6) | (3 << 9);
        self.put(
            command::CREATE_OBJECT,
            object::SAMPLER_VIEW,
            &[
                handle,
                resource,
                format | (TEXTURE_2D << 24),
                0,
                0,
                IDENTITY,
            ],
        );
    }

    /// The nearest texel, edges repeated, one level: what copying pixels wants.
    pub fn create_nearest_sampler(&mut self, handle: u32) {
        const CLAMP_TO_EDGE: u32 = 2;
        const NO_MIPMAPS: u32 = 2;
        let state =
            CLAMP_TO_EDGE | (CLAMP_TO_EDGE << 3) | (CLAMP_TO_EDGE << 6) | (NO_MIPMAPS << 11);
        self.put(
            command::CREATE_OBJECT,
            object::SAMPLER_STATE,
            &[handle, state, 0, 0, 0, 0, 0, 0, 0],
        );
    }

    /// The textures a stage reads as `SAMP[0]`, `SAMP[1]` and so on.
    pub fn set_sampler_views(&mut self, stage: u32, views: &[u32]) {
        let mut payload = Vec::with_capacity(2 + views.len());
        payload.extend_from_slice(&[stage, 0]);
        payload.extend_from_slice(views);
        self.put(command::SET_SAMPLER_VIEWS, 0, &payload);
    }

    /// And how it reads each of them.
    pub fn bind_samplers(&mut self, stage: u32, samplers: &[u32]) {
        let mut payload = Vec::with_capacity(2 + samplers.len());
        payload.extend_from_slice(&[stage, 0]);
        payload.extend_from_slice(samplers);
        self.put(command::BIND_SAMPLER_STATES, 0, &payload);
    }

    /// Filled triangles, depth clipping on, pixel centres at half.
    pub fn create_rasterizer(&mut self, handle: u32, cull: Cull, front_anticlockwise: bool) {
        const DEPTH_CLIP: u32 = 1 << 1;
        const HALF_PIXEL_CENTER: u32 = 1 << 29;
        const FRONT_CCW: u32 = 1 << 15;
        let cull = match cull {
            Cull::None => 0,
            Cull::Back => 2 << 8,
        };
        let front = if front_anticlockwise { FRONT_CCW } else { 0 };
        self.put(
            command::CREATE_OBJECT,
            object::RASTERIZER,
            &[
                handle,
                DEPTH_CLIP | HALF_PIXEL_CENTER | cull | front,
                1.0f32.to_bits(),
                0,
                0,
                1.0f32.to_bits(),
                0,
                0,
                0,
            ],
        );
    }

    /// Depth testing: nearer wins and is written, or no test at all.
    pub fn create_depth_state(&mut self, handle: u32, test: bool) {
        const ENABLED: u32 = 1 << 0;
        const WRITE: u32 = 1 << 1;
        const LESS: u32 = 1 << 2;
        let first = if test { ENABLED | WRITE | LESS } else { 0 };
        self.put(
            command::CREATE_OBJECT,
            object::DSA,
            &[handle, first, 0, 0, 0],
        );
    }

    /// Make a state object current.
    pub fn bind(&mut self, kind: u32, handle: u32) {
        self.put(command::BIND_OBJECT, kind, &[handle]);
    }

    /// Forget a state object, so its handle can be used again.
    pub fn destroy(&mut self, kind: u32, handle: u32) {
        self.put(command::DESTROY_OBJECT, kind, &[handle]);
    }

    /// A shader, from TGSI text, which the host compiles for its own GPU.
    pub fn create_shader(&mut self, handle: u32, stage: u32, text: &str) {
        let mut bytes = Vec::from(text.as_bytes());
        // The host reads up to a nul and requires one.
        bytes.push(0);
        let length = bytes.len() as u32;
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        // The host sizes its token buffer from this, so it must not be short.
        // A token is at least a byte of text, so the length is enough.
        let tokens = length.max(300);
        let mut payload = Vec::with_capacity(5 + bytes.len() / 4);
        payload.extend_from_slice(&[handle, stage, length, tokens, 0]);
        payload.extend(
            bytes
                .chunks(4)
                .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
        );
        self.put(command::CREATE_OBJECT, object::SHADER, &payload);
    }

    pub fn bind_shader(&mut self, handle: u32, stage: u32) {
        self.put(command::BIND_SHADER, 0, &[handle, stage]);
    }

    /// How vertices are laid out: an offset and a format per attribute, all
    /// from vertex buffer 0.
    pub fn create_vertex_elements(&mut self, handle: u32, attributes: &[(u32, u32)]) {
        let mut payload = Vec::with_capacity(1 + attributes.len() * 4);
        payload.push(handle);
        for (offset, format) in attributes {
            payload.extend_from_slice(&[*offset, 0, 0, *format]);
        }
        self.put(command::CREATE_OBJECT, object::VERTEX_ELEMENTS, &payload);
    }

    /// Write words into a buffer resource, in the stream itself.
    pub fn write_buffer(&mut self, resource: u32, offset: u32, data: &[u32]) {
        let mut payload = Vec::with_capacity(11 + data.len());
        payload.extend_from_slice(&[
            resource,
            0,
            0,
            0,
            0,
            offset,
            0,
            0,
            (data.len() * 4) as u32,
            1,
            1,
        ]);
        payload.extend_from_slice(data);
        self.put(command::RESOURCE_INLINE_WRITE, 0, &payload);
    }

    /// Draw from this buffer, `stride` bytes a vertex.
    pub fn set_vertex_buffer(&mut self, stride: u32, offset: u32, resource: u32) {
        self.put(command::SET_VERTEX_BUFFERS, 0, &[stride, offset, resource]);
    }

    /// The constants a stage's shader reads as `CONST[n]`, four floats each.
    pub fn set_constants(&mut self, stage: u32, values: &[f32]) {
        let mut payload = Vec::with_capacity(2 + values.len());
        payload.extend_from_slice(&[stage, 0]);
        payload.extend(values.iter().map(|value| value.to_bits()));
        self.put(command::SET_CONSTANT_BUFFER, 0, &payload);
    }

    /// Draw `count` vertices as triangles, starting at `first`.
    pub fn draw_triangles(&mut self, first: u32, count: u32) {
        const TRIANGLES: u32 = 4;
        self.put(
            command::DRAW_VBO,
            0,
            &[
                first,
                count,
                TRIANGLES,
                0,
                1,
                0,
                0,
                0,
                0,
                first,
                (first + count).saturating_sub(1),
                0,
            ],
        );
    }
}
