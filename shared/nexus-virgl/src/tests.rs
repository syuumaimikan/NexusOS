use super::math::{cos, sin, Matrix};
use super::*;

#[test]
fn sine_is_close_over_several_turns() {
    let mut worst = 0.0f32;
    for step in -2000..=2000 {
        let angle = step as f32 * 0.01;
        worst = worst.max((sin(angle) - angle.sin()).abs());
        worst = worst.max((cos(angle) - angle.cos()).abs());
    }
    assert!(worst < 2e-5, "worst error {worst}");
}

#[test]
fn headers_carry_their_payload_length() {
    let mut commands = Commands::new();
    commands.create_surface(1, 2, format::B8G8R8X8_UNORM);
    commands.set_framebuffer(&[1], Some(3));
    commands.set_viewport(640, 480, true);
    commands.clear([0.0, 0.0, 0.0, 1.0], Some(1.0));
    commands.create_opaque_blend(4);
    commands.create_rasterizer(5, Cull::None, true);
    commands.create_depth_state(6, true);
    commands.bind(object::DSA, 6);
    commands.create_shader(7, stage::VERTEX, "VERT\nEND\n");
    commands.bind_shader(7, stage::VERTEX);
    commands.create_vertex_elements(8, &[(0, format::R32G32B32A32_FLOAT), (16, 31)]);
    commands.write_buffer(9, 0, &[1, 2, 3]);
    commands.set_vertex_buffer(32, 0, 9);
    commands.set_constants(stage::VERTEX, &[1.0; 8]);
    commands.draw_triangles(0, 36);

    // Walk the stream by its own headers: every one must land exactly on the
    // next, and the walk must end exactly at the end.
    let words = commands.words();
    let mut at = 0;
    let mut seen = alloc::vec::Vec::new();
    while at < words.len() {
        let length = (words[at] >> 16) as usize;
        seen.push(words[at] & 0xff);
        at += 1 + length;
    }
    assert_eq!(at, words.len());
    assert_eq!(
        seen,
        [1, 5, 4, 7, 1, 1, 1, 2, 1, 31, 1, 9, 6, 12, 8],
        "commands in the order written"
    );
}

#[test]
fn fixed_layouts_match_the_protocol() {
    let length = |write: &dyn Fn(&mut Commands)| {
        let mut commands = Commands::new();
        write(&mut commands);
        (commands.words()[0] >> 16) as usize
    };
    // The lengths virglrenderer checks each command against.
    assert_eq!(length(&|c| c.create_surface(1, 2, 2)), 5);
    assert_eq!(length(&|c| c.set_viewport(8, 8, false)), 7);
    assert_eq!(length(&|c| c.clear([0.0; 4], None)), 8);
    assert_eq!(length(&|c| c.create_opaque_blend(1)), 11);
    assert_eq!(length(&|c| c.create_rasterizer(1, Cull::Back, false)), 9);
    assert_eq!(length(&|c| c.create_depth_state(1, true)), 5);
    assert_eq!(length(&|c| c.set_vertex_buffer(1, 0, 1)), 3);
    assert_eq!(length(&|c| c.draw_triangles(0, 3)), 12);
}

#[test]
fn a_shader_is_nul_terminated_and_padded() {
    let mut commands = Commands::new();
    commands.create_shader(1, stage::FRAGMENT, "FRAG\n");
    let words = commands.words();
    // "FRAG\n" and a nul is six bytes, padded to two words.
    assert_eq!(words[3], 6);
    assert_eq!(words.len(), 1 + 5 + 2);
    assert_eq!(words[6].to_le_bytes(), *b"FRAG");
    assert_eq!(words[7].to_le_bytes(), [b'\n', 0, 0, 0]);
}

#[test]
fn the_depth_clear_value_is_a_double() {
    let mut commands = Commands::new();
    commands.clear([0.0; 4], Some(1.0));
    let words = commands.words();
    let depth = u64::from(words[6]) | (u64::from(words[7]) << 32);
    assert_eq!(f64::from_bits(depth), 1.0);
    assert_eq!(words[1], (1 << 2) | 1, "colour and depth both cleared");
}

#[test]
fn a_viewport_can_put_the_top_first() {
    let mut commands = Commands::new();
    commands.set_viewport(640, 480, true);
    let words = commands.words();
    assert_eq!(f32::from_bits(words[2]), 320.0);
    assert_eq!(f32::from_bits(words[3]), -240.0);
    assert_eq!(f32::from_bits(words[6]), 240.0);
}

#[test]
fn a_viewport_can_cover_part_of_the_target() {
    let mut commands = Commands::new();
    // Below a 32-pixel title bar on a 640 by 480 window.
    commands.set_viewport_area(0, 32, 640, 448, true);
    let words = commands.words();
    assert_eq!(f32::from_bits(words[2]), 320.0);
    assert_eq!(f32::from_bits(words[3]), -224.0);
    assert_eq!(f32::from_bits(words[5]), 320.0);
    // Clip space's top lands on row 32 and its bottom on row 480.
    assert_eq!(f32::from_bits(words[6]) - 224.0, 32.0);
    assert_eq!(f32::from_bits(words[6]) + 224.0, 480.0);
}

#[test]
fn matrices_compose_in_the_order_written() {
    let moved = Matrix::translation(1.0, 2.0, 3.0);
    let turned = Matrix::turn_y(core::f32::consts::FRAC_PI_2);
    // Turn first, then move.
    let both = moved.then_after(&turned);
    let point = both.apply([1.0, 0.0, 0.0, 1.0]);
    // A quarter turn about y takes +x to -z.
    assert!((point[0] - 1.0).abs() < 1e-5, "{point:?}");
    assert!((point[1] - 2.0).abs() < 1e-5, "{point:?}");
    assert!((point[2] - 2.0).abs() < 1e-5, "{point:?}");
}

#[test]
fn unrotate_undoes_a_rotation() {
    let turned = Matrix::turn_x(0.7).then_after(&Matrix::turn_y(1.3));
    let direction = [0.3, -0.5, 0.8];
    let there = turned.apply([direction[0], direction[1], direction[2], 0.0]);
    let back = turned.unrotate([there[0], there[1], there[2]]);
    for axis in 0..3 {
        assert!((back[axis] - direction[axis]).abs() < 1e-5, "{back:?}");
    }
}

#[test]
fn perspective_puts_near_and_far_at_the_ends_of_clip_space() {
    let projection = Matrix::perspective(1.0, 1.0, 1.0, 10.0);
    let near = projection.apply([0.0, 0.0, -1.0, 1.0]);
    let far = projection.apply([0.0, 0.0, -10.0, 1.0]);
    assert!((near[2] / near[3] + 1.0).abs() < 1e-5);
    assert!((far[2] / far[3] - 1.0).abs() < 1e-5);
}

#[test]
fn textures_have_the_layouts_the_host_reads() {
    let mut commands = Commands::new();
    commands.create_sampler_view(7, 40, format::B8G8R8A8_UNORM);
    let words = commands.words();
    assert_eq!(
        words[0],
        header(command::CREATE_OBJECT, object::SAMPLER_VIEW, 6)
    );
    assert_eq!(&words[1..3], &[7, 40]);
    assert_eq!(words[3] & 0x00ff_ffff, format::B8G8R8A8_UNORM);
    assert_eq!(words[3] >> 24, 2, "a 2D texture");
    // Three bits a channel: x, y, z, w.
    assert_eq!(
        [0, 3, 6, 9].map(|shift| (words[6] >> shift) & 7),
        [0, 1, 2, 3]
    );

    let mut commands = Commands::new();
    commands.create_nearest_sampler(8);
    assert_eq!(
        commands.words()[0],
        header(command::CREATE_OBJECT, object::SAMPLER_STATE, 9)
    );
    // Nearest both ways, which is zero in both filter fields.
    assert_eq!((commands.words()[2] >> 9) & 3, 0);
    assert_eq!((commands.words()[2] >> 13) & 3, 0);

    let mut commands = Commands::new();
    commands.set_sampler_views(stage::FRAGMENT, &[7, 9]);
    commands.bind_samplers(stage::FRAGMENT, &[8, 8]);
    assert_eq!(
        commands.words(),
        &[
            header(command::SET_SAMPLER_VIEWS, 0, 4),
            stage::FRAGMENT,
            0,
            7,
            9,
            header(command::BIND_SAMPLER_STATES, 0, 4),
            stage::FRAGMENT,
            0,
            8,
            8,
        ]
    );
}

#[test]
fn a_premultiplied_blend_keeps_what_the_alpha_leaves() {
    let mut commands = Commands::new();
    commands.create_premultiplied_blend(3);
    let target = commands.words()[4];
    assert_eq!(target & 1, 1, "blending is on");
    assert_eq!((target >> 4) & 0x1f, 1, "source as it is");
    assert_eq!((target >> 9) & 0x1f, 0x13, "destination by one minus alpha");
    assert_eq!(target >> 27, 0xf, "every channel written");
}
