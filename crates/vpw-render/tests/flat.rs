//! The flat engine, measured against the renderer it photographs.
//!
//! The whole promise of `crate::flat` is that a player on a weak machine sees
//! *the same picture*: the base photograph is the real render of the dark
//! table, and each lamp's sprite is the real render's own difference. So the
//! test is the promise, verbatim — photograph the table flat, render it for
//! real, and compare the pixels. Then flip a lamp and compare again, because
//! the sprites' entire job is to track the lamps live.
//!
//! Like the other renderer tests these need a GPU adapter, share one behind a
//! mutex, and skip themselves when there is none.

use std::sync::{Mutex, MutexGuard, OnceLock};
use vpw_math::{Mat4, Vec3};
use vpw_render::Camera;
use vpw_render::offscreen::Offscreen;
use vpw_table::geometry::{Bounds, Lighting, Mesh, MeshKind, Scene, Vertex};
use vpw_table::light::Light;

const W: u32 = 160;
const H: u32 = 160;

static GPU: OnceLock<Option<Mutex<Offscreen>>> = OnceLock::new();

fn gpu() -> Option<MutexGuard<'static, Offscreen>> {
    let cell = GPU.get_or_init(|| match pollster::block_on(Offscreen::new(W, H)) {
        Ok(g) => Some(Mutex::new(g)),
        Err(e) => {
            eprintln!("skipped: no GPU adapter ({e})");
            None
        }
    });
    Some(
        cell.as_ref()?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// A floor with an insert lamp on it — the smallest scene where the flat
/// engine has both a base to photograph and a lamp to make a sprite of.
fn floor_with_lamp() -> Scene {
    let half = 500.0;
    let v = |x: f32, y: f32| Vertex {
        pos: [x, y, 0.0],
        normal: [0.0, 0.0, 1.0],
        uv: [0.0, 0.0],
    };
    let floor = Mesh {
        name: "Floor".into(),
        vertices: vec![
            v(-half, -half),
            v(half, -half),
            v(half, half),
            v(-half, half),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        transform: Mat4::IDENTITY,
        image: String::new(),
        material: "floor".into(),
        visible: true,
        clamp: false,
        scenery: false,
        kind: MeshKind::Playfield,
        additive: None,
        depth_bias: 0.0,
        disable_lighting: 0.0,
        disable_lighting_below: 0.0,
    };

    let lamp = 60.0;
    let light = Light {
        scenery: false,
        name: "Lamp".into(),
        vertices: vec![
            [-lamp, -lamp, 1.0],
            [lamp, -lamp, 1.0],
            [lamp, lamp, 1.0],
            [-lamp, lamp, 1.0],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        center: Vec3::new(0.0, 0.0, 1.0),
        falloff_radius: lamp * 1.5,
        falloff_power: 2.0,
        intensity: 12.0,
        color: [1.0, 0.9, 0.6],
        color2: [1.0, 0.9, 0.6],
        state: 1.0,
        blinking: false,
        is_bulb: false,
        sort_depth: 0.0,
        transmission_scale: 0.5,
        modulate: 0.0,
        // One frame against one frame: a fade would measure the fade.
        fader: vpw_table::light::Fader::None,
        fade_up: 0.2,
        fade_down: 0.2,
        blink: vec![true],
        blink_interval: 125.0,
        uvs: Vec::new(),
        image: String::new(),
        image_mode: false,
        surface_material: "floor".into(),
        surface_image: String::new(),
    };

    Scene {
        effects: Default::default(),
        gate_depths: Default::default(),
        view: vpw_table::geometry::AuthoredView::default(),
        cabinet: vpw_table::geometry::AuthoredView::default(),
        cabinet_panels: Default::default(),
        built_head: true,
        meshes: vec![floor],
        physics: vpw_table::geometry::TablePhysics {
            profile: Default::default(),
            slope_deg: 6.0,
            gravity: 0.0,
            default_scatter_deg: 0.0,
            difficulty: 0.0,
        },
        materials: vec![vpw_table::geometry::Material {
            name: "floor".into(),
            base_color: [0.3, 0.3, 0.3],
            glossy_color: [0.0; 3],
            clearcoat_color: [0.0; 3],
            is_metal: false,
            roughness: 0.0,
            wrap_lighting: 0.0,
            glossy_image_lerp: 0.0,
            edge: 1.0,
            edge_alpha: 1.0,
            thickness: 0.05,
            opacity: 1.0,
            opacity_active: false,
        }],
        images: Vec::new(),
        playfield: Bounds {
            min: Vec3::new(-half, -half, 0.0),
            max: Vec3::new(half, half, 0.0),
        },
        playfield_image: String::new(),
        playfield_material: "floor".into(),
        env_image: String::new(),
        ball_decal: String::new(),
        backdrop_image: String::new(),
        glass_is_backdrop: false,
        backdrop_color: [0.0; 3],
        score_windows: Default::default(),
        head_windows: Vec::new(),
        display_panel: None,
        lighting: Lighting {
            lights: [Vec3::new(0.0, 0.0, 800.0), Vec3::new(0.0, 0.0, 800.0)],
            emission: [0.4, 0.4, 0.4],
            ambient: [0.1, 0.1, 0.1],
            range: 3000.0,
            env_scale: 0.0,
            global: 1.0,
            exposure: 1.0,
            tone_mapper: Default::default(),
            bloom_strength: 0.0,
            reflection_strength: 0.0,
        },
        lights: vec![light],
        flashers: Vec::new(),
    }
}

fn top_down() -> Camera {
    let mut c = Camera::framing(
        Vec3::new(-500.0, -500.0, 0.0),
        Vec3::new(500.0, 500.0, 0.0),
        W as f32 / H as f32,
    );
    c.inclination = 89.0;
    c
}

/// Mean absolute difference per channel, 0-255 scale.
fn mean_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / a.len() as f64
}

fn worst_diff(a: &[u8], b: &[u8]) -> u8 {
    let channels = a.iter().zip(b);
    channels.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
}

fn mean(img: &[u8]) -> f64 {
    img.iter().map(|&v| u64::from(v)).sum::<u64>() as f64 / img.len() as f64
}

#[test]
fn the_flat_photograph_matches_the_render() {
    let Some(mut gpu) = gpu() else { return };
    let scene = floor_with_lamp();
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.set_bloom(0.0);

    // The real render, lamp lit — the file leaves it lit.
    let real = gpu.render(&uploaded, &camera);
    assert!(mean(&real) > 1.0, "the reference must not be black");

    // The same frame out of the photographs.
    gpu.flat_on(&uploaded, &camera);
    let flat = gpu.render(&uploaded, &camera);
    let diff = mean_diff(&real, &flat);
    assert!(
        diff < 3.0,
        "the flat frame must be the rendered frame: mean difference {diff:.2}"
    );

    // And the way back returns the real renderer, bit for bit the same
    // question it was asked before.
    gpu.flat_off();
    let back = gpu.render(&uploaded, &camera);
    let diff = mean_diff(&real, &back);
    assert!(diff < 0.5, "flat off must restore the render: {diff:.2}");
}

#[test]
fn a_hidden_score_display_stays_out_of_the_flat_frame() {
    let Some(mut gpu) = gpu() else { return };
    let mut scene = floor_with_lamp();
    scene.lights.clear();
    let camera = top_down();
    gpu.set_bloom(0.0);
    gpu.upload_lights(&scene);
    let bare = gpu.upload(&scene);
    gpu.flat_on(&bare, &camera);
    let without = gpu.render(&bare, &camera);

    // A display lying on the floor, in view of the camera.
    let mut display = scene.meshes[0].clone();
    for vertex in &mut display.vertices {
        vertex.pos = [vertex.pos[0] * 0.4, vertex.pos[1] * 0.4, 20.0];
    }
    display.image = vpw_table::backbox::DISPLAY_IMAGE.into();
    display.kind = MeshKind::Backbox;
    scene.meshes.push(display);
    scene.images.push(vpw_table::geometry::Image {
        name: vpw_table::backbox::DISPLAY_IMAGE.into(),
        encoded: None,
        rgba: Some([255, 120, 0, 255].repeat(64)),
        width: 8,
        height: 8,
        alpha_test: -1.0,
        has_alpha: true,
        redrawn: true,
    });
    let mut uploaded = gpu.upload(&scene);
    gpu.flat_on(&uploaded, &camera);
    let shown = gpu.render(&uploaded, &camera);
    assert!(mean_diff(&without, &shown) > 1.0, "the display is in view");

    assert!(uploaded.show_machine_display(false));
    gpu.flat_on(&uploaded, &camera);
    let hidden = gpu.render(&uploaded, &camera);
    gpu.flat_off();
    assert!(worst_diff(&without, &hidden) <= 1);
}

#[test]
fn a_lamp_switches_in_the_flat_world() {
    let Some(mut gpu) = gpu() else { return };
    let scene = floor_with_lamp();
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.set_bloom(0.0);

    // References from the real renderer: lamp on, lamp off.
    let real_on = gpu.render(&uploaded, &camera);
    gpu.lights.set_state(0, 0.0, 1.0);
    let real_off = gpu.render(&uploaded, &camera);
    assert!(
        mean_diff(&real_on, &real_off) > 0.5,
        "the lamp must matter to the reference"
    );

    // The flat world, asked the same two questions. The bake runs with the
    // lamp off, which must not matter: sprites are photographed at full
    // power regardless of where the switches stand.
    gpu.flat_on(&uploaded, &camera);
    let flat_off = gpu.render(&uploaded, &camera);
    let diff_off = mean_diff(&real_off, &flat_off);
    assert!(
        diff_off < 3.0,
        "flat with the lamp off must match the dark render: {diff_off:.2}"
    );

    gpu.lights.set_state(0, 1.0, 1.0);
    let flat_on = gpu.render(&uploaded, &camera);
    let diff_on = mean_diff(&real_on, &flat_on);
    assert!(
        diff_on < 3.0,
        "flat with the lamp on must match the lit render: {diff_on:.2}"
    );

    // Leave the world as found for the other tests.
    gpu.flat_off();
}

/// Tables lay cut-out artwork over the whole field, and the flippers and the
/// ball play underneath it.
#[test]
fn a_ball_is_seen_through_the_holes_of_a_sheet() {
    let Some(mut held) = gpu() else { return };
    let gpu = &mut *held;
    let mut scene = floor_with_lamp();
    let mut sheet = scene.meshes[0].clone();
    sheet.name = "Sheet".into();
    sheet.kind = MeshKind::Primitive;
    sheet.image = "holes".into();
    for vertex in &mut sheet.vertices {
        vertex.pos[2] = 205.0;
    }
    scene.meshes.push(sheet);
    scene.images.push(vpw_table::geometry::Image {
        name: "holes".into(),
        encoded: None,
        rgba: Some(vec![0; 4 * 4 * 4]),
        width: 4,
        height: 4,
        has_alpha: true,
        alpha_test: 0.5,
        redrawn: false,
    });
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.upload_dynamic(&scene, &[]);
    gpu.set_bloom(0.0);
    gpu.flat_on(&uploaded, &camera);
    let empty = gpu.render(&uploaded, &camera);
    let ball = Mat4::from_scale_rotation_translation(
        Vec3::splat(100.0),
        vpw_math::Quat::IDENTITY,
        Vec3::new(200.0, 200.0, 100.0),
    );
    gpu.dynamic
        .as_mut()
        .expect("uploaded above")
        .set_ball_transform(0, Some(ball));
    let played = gpu.render(&uploaded, &camera);
    gpu.flat_off();
    gpu.dynamic = None;
    let diff = mean_diff(&empty, &played);
    assert!(diff > 0.2, "the ball is hidden by a hole: {diff:.3}");
}

/// The empty part of the picture skips the work of the full one. It has to
/// come out the same color, and shrink when something moves into it.
#[test]
fn the_empty_part_of_a_flat_frame_is_the_rendered_one() {
    use vpw_table::geometry::ToneMapper;
    for tone_mapper in [
        ToneMapper::Reinhard,
        ToneMapper::AgX,
        ToneMapper::Filmic,
        ToneMapper::Neutral,
    ] {
        check_the_empty_part(tone_mapper, 0.0);
    }
    check_the_empty_part(ToneMapper::Reinhard, 1.0);
}

fn check_the_empty_part(tone_mapper: vpw_table::geometry::ToneMapper, bloom: f32) {
    let Some(mut held) = gpu() else { return };
    let gpu = &mut *held;
    let mut scene = floor_with_lamp();
    scene.lighting.tone_mapper = tone_mapper;
    let mut camera = Camera::framing(
        Vec3::new(-2000.0, -2000.0, 0.0),
        Vec3::new(2000.0, 2000.0, 0.0),
        W as f32 / H as f32,
    );
    camera.inclination = 89.0;
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.upload_dynamic(&scene, &[]);
    gpu.set_bloom(bloom);
    let ball = Mat4::from_scale_rotation_translation(
        Vec3::splat(150.0),
        vpw_math::Quat::IDENTITY,
        Vec3::new(1500.0, 0.0, 150.0),
    );
    let mut frames = |flat: bool| {
        if flat {
            gpu.flat_on(&uploaded, &camera);
        }
        [None, Some(ball)].map(|pose| {
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_ball_transform(0, pose);
            gpu.render(&uploaded, &camera)
        })
    };
    let real = frames(false);
    let flat = frames(true);
    gpu.flat_off();
    gpu.dynamic = None;
    assert!(mean_diff(&real[0], &real[1]) > 0.05, "the ball is in shot");
    for (real, flat) in real.iter().zip(&flat) {
        assert_eq!(real[..4], flat[..4], "the empty corner, {tone_mapper:?}");
        let diff = mean_diff(real, flat);
        assert!(diff < 0.5, "mean difference {diff:.3}");
    }
}

/// A ball-shaped toy the script could move.
fn toy(at: Vec3) -> vpw_table::animation::AnimatedPart {
    let mut mesh = vpw_table::ball::mesh();
    mesh.name = "Toy".into();
    mesh.transform = toy_place(at);
    vpw_table::animation::AnimatedPart {
        mesh,
        base: Mat4::IDENTITY,
        local: Mat4::IDENTITY,
        anim: vpw_table::animation::Animation::Fixed,
    }
}

fn toy_place(at: Vec3) -> Mat4 {
    Mat4::from_translation(at) * Mat4::from_scale(Vec3::splat(100.0))
}

/// A picture that is only worth anything if nobody can tell: every frame here
/// is compared with the one a fresh flat engine draws, where nothing has kept
/// still for long enough yet.
#[test]
fn what_keeps_still_looks_the_same_from_a_picture() {
    // One device at a time: some drivers crash when several are made at once.
    let _others = gpu();
    let gpu = pollster::block_on(Offscreen::with_samples(W, H, Some(1)));
    let Ok(mut gpu) = gpu else { return };
    let mut scene = floor_with_lamp();
    scene.lights[0].falloff_radius = 700.0;
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    let (left, right) = (Vec3::new(-150.0, 0.0, 100.0), Vec3::new(150.0, 0.0, 100.0));
    gpu.upload_dynamic(&scene, &[toy(left), toy(right)]);
    gpu.set_bloom(0.0);
    let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
    dynamic.set_part_tint(0, [1.0, 0.0, 0.0]);

    let place = |gpu: &mut Offscreen, piece: usize, at: Vec3| {
        let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
        dynamic.set_part_transform(piece, toy_place(at));
    };
    let settle = |gpu: &mut Offscreen| {
        for _ in 0..60 {
            gpu.render(&uploaded, &camera);
        }
        let picture = gpu.render(&uploaded, &camera);
        (picture, gpu.flat_savings())
    };
    let fresh = |gpu: &mut Offscreen| {
        gpu.flat_on(&uploaded, &camera);
        let picture = gpu.render(&uploaded, &camera);
        assert_eq!(gpu.flat_savings().0, 0);
        picture
    };
    let same = |what: &str, a: &[u8], b: &[u8]| {
        let diff = mean_diff(a, b);
        assert!(diff < 0.1, "{what}: {diff:.3}");
    };

    let live = fresh(&mut gpu);
    let (settled, savings) = settle(&mut gpu);
    assert_eq!(savings, (2, true));
    same("two toys at rest", &live, &settled);

    // One moves partly under the other, whose picture has to hide it.
    let below = Vec3::new(80.0, 0.0, -40.0);
    place(&mut gpu, 0, left + Vec3::X);
    gpu.render(&uploaded, &camera);
    place(&mut gpu, 0, below);
    let under = gpu.render(&uploaded, &camera);
    assert_eq!(gpu.flat_savings().0, 1, "only the one that moved is live");
    let above = Vec3::new(80.0, 0.0, 260.0);
    place(&mut gpu, 0, above);
    let over = gpu.render(&uploaded, &camera);
    let hidden = mean_diff(&under, &over);
    assert!(hidden > 0.5, "the two must differ: {hidden:.3}");

    gpu.lights.set_state(0, 0.0, 1.0);
    let dark = gpu.render(&uploaded, &camera);
    assert!(gpu.flat_savings().1);
    same("a steady lamp goes out", &fresh(&mut gpu), &dark);
    gpu.lights.set_state(0, 1.0, 1.0);
    same("a toy above another", &fresh(&mut gpu), &over);
    place(&mut gpu, 0, below);
    same("a toy under another", &fresh(&mut gpu), &under);

    // One that kept still and changes once does not wait for its new picture.
    settle(&mut gpu);
    let tint = |gpu: &mut Offscreen, tint| {
        let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
        dynamic.set_part_tint(0, tint);
    };
    tint(&mut gpu, [0.0, 1.0, 0.0]);
    let recolored = gpu.render(&uploaded, &camera);
    assert_eq!(gpu.flat_savings().0, 2, "pictured in the same frame");
    // Changing again right away would leave it live, had it no picture yet.
    tint(&mut gpu, [1.0, 0.0, 0.0]);
    let restored = gpu.render(&uploaded, &camera);
    assert_eq!(gpu.flat_savings().0, 2, "the picture it had before");
    same("the color it had", &fresh(&mut gpu), &restored);
    let changes = worst_diff(&recolored, &restored);
    assert!(changes > 50, "the color must show: {changes}");
    tint(&mut gpu, [0.0, 1.0, 0.0]);
    same("another color", &fresh(&mut gpu), &recolored);
    tint(&mut gpu, [1.0, 0.0, 0.0]);

    // No lamp throws the shadow of a ball on them, so the pictures still hold.
    settle(&mut gpu);
    let ball =
        Mat4::from_translation(Vec3::new(150.0, 0.0, 260.0)) * Mat4::from_scale(Vec3::splat(25.0));
    let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
    dynamic.set_ball_transform(0, Some(ball));
    let beside = gpu.render(&uploaded, &camera);
    assert_eq!(gpu.flat_savings().0, 2);
    same("a ball next to a toy", &fresh(&mut gpu), &beside);
}

/// The same for what can be seen through. The light of the lamps behind is not
/// in the pictures, and has to come through them all the same.
#[test]
fn glass_looks_the_same_from_a_picture() {
    let _others = gpu();
    let gpu = pollster::block_on(Offscreen::with_samples(W, H, Some(1)));
    let Ok(mut gpu) = gpu else { return };
    let mut scene = floor_with_lamp();
    scene.lights[0].falloff_radius = 700.0;
    let mut glass = scene.materials[0].clone();
    glass.name = "glass".into();
    glass.base_color = [0.7, 0.3, 0.2];
    glass.opacity = 0.5;
    glass.opacity_active = true;
    scene.materials.push(glass);
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    let places = [
        Vec3::new(-60.0, 0.0, 150.0),
        Vec3::new(40.0, 30.0, 300.0),
        Vec3::new(130.0, -90.0, 220.0),
    ];
    let mut parts = places.map(toy);
    for part in &mut parts[..2] {
        part.mesh.material = "glass".into();
        part.anim = vpw_table::animation::Animation::Primitive {
            index: 0,
            origin_z: 0.0,
            depth_mask: true,
            lamp_index: None,
        };
    }
    gpu.upload_dynamic(&scene, &parts);
    gpu.set_bloom(0.0);

    let place = |gpu: &mut Offscreen, piece: usize, at: Vec3| {
        let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
        dynamic.set_part_transform(piece, toy_place(at));
    };
    let ball =
        Mat4::from_translation(Vec3::new(-60.0, 0.0, 30.0)) * Mat4::from_scale(Vec3::splat(25.0));
    // Whether the lamp is lit, where the second glass is, and if a ball runs
    // under the first, with how many of the three are pictures then.
    let moments = [
        (1.0, places[1], None, 3),
        (0.0, places[1], None, 3),
        (1.0, places[1], Some(ball), 3),
        (1.0, Vec3::new(-20.0, 60.0, 300.0), None, 2),
    ];
    let mut frames = |pictured: bool| {
        moments.map(|(lamp, at, ball, count)| {
            place(&mut gpu, 1, places[1]);
            gpu.lights.set_state(0, 1.0, 1.0);
            gpu.flat_on(&uploaded, &camera);
            for _ in 0..if pictured { 60 } else { 0 } {
                gpu.render(&uploaded, &camera);
            }
            // On the way there, or it would be pictured at once.
            place(&mut gpu, 1, (places[1] + at) * 0.5);
            gpu.render(&uploaded, &camera);
            place(&mut gpu, 1, at);
            gpu.lights.set_state(0, lamp, 1.0);
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_ball_transform(0, ball);
            // The light that comes through is refreshed every few frames.
            for _ in 0..8 {
                gpu.render(&uploaded, &camera);
            }
            let picture = gpu.render(&uploaded, &camera);
            let expected = if pictured { count } else { 0 };
            assert_eq!(gpu.flat_savings().0, expected);
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_ball_transform(0, None);
            picture
        })
    };
    let live = frames(false);
    let settled = frames(true);
    let shows = mean_diff(&live[0], &live[1]);
    assert!(shows > 0.5, "the lamp has to show: {shows:.3}");
    for (moment, (live, settled)) in live.iter().zip(&settled).enumerate() {
        let diff = mean_diff(live, settled);
        println!("moment {moment}: {diff:.3}, lamp {shows:.3}");
        assert!(diff < 0.1, "moment {moment}: mean difference {diff:.3}");
    }
}

/// A table fades its lit plastics in and out by their opacity, a little in
/// every frame.
#[test]
fn a_fading_piece_needs_no_new_pictures() {
    let _others = gpu();
    let gpu = pollster::block_on(Offscreen::with_samples(W, H, Some(1)));
    let Ok(mut gpu) = gpu else { return };
    let mut scene = floor_with_lamp();
    scene.lights[0].falloff_radius = 700.0;
    let mut plastic = scene.materials[0].clone();
    plastic.name = "Plastic".into();
    plastic.base_color = [0.7, 0.3, 0.2];
    plastic.edge_alpha = 0.0;
    plastic.opacity_active = true;
    plastic.opacity = 1.0;
    scene.materials.push(plastic.clone());
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    // Flat, so that it never covers itself.
    let mut part = toy(Vec3::new(20.0, 30.0, 150.0));
    let sheet = vpw_table::ball::shadow_mesh();
    (part.mesh.vertices, part.mesh.indices) = (sheet.vertices, sheet.indices);
    part.mesh.material = plastic.name.clone();
    part.anim = vpw_table::animation::Animation::Primitive {
        index: 0,
        origin_z: 0.0,
        depth_mask: true,
        lamp_index: None,
    };
    gpu.upload_dynamic(&scene, &[part]);
    gpu.set_bloom(0.0);
    gpu.flat_on(&uploaded, &camera);
    let mut show = |opacity: f32, frames: usize| {
        plastic.opacity = opacity;
        let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
        dynamic.set_material(&plastic);
        for _ in 1..frames {
            gpu.render(&uploaded, &camera);
        }
        let picture = gpu.render(&uploaded, &camera);
        (picture, gpu.flat_savings().0)
    };
    const STEPS: [f32; 5] = [1.0, 0.85, 0.5, 0.15, 0.0];
    // Moving on before anything is pictured.
    let live = STEPS.map(|opacity| show(opacity, 1).0);
    let gone = mean_diff(&live[0], &live[4]);
    assert!(gone > 0.5, "the fade has to show: {gone:.3}");
    show(0.7, 60);
    for (opacity, live) in STEPS[1..].iter().zip(&live[1..]) {
        let (faded, pictured) = show(*opacity, 1);
        assert_eq!(pictured, 1, "{opacity} is drawn from the picture");
        let worst = worst_diff(live, &faded);
        println!("{opacity}: {worst}");
        assert!(worst <= 2, "{opacity}: {worst}");
    }
}

/// A square with nothing but a color, standing over the floor.
fn flasher(
    [left, top, right, bottom]: [f32; 4],
    height: f32,
    blend_mode: vpw_table::flasher::BlendMode,
    (color, alpha): ([f32; 3], f32),
) -> vpw_table::flasher::Flasher {
    use vpin::vpx::gameitem::{dragpoint::DragPoint, flasher::Flasher};
    let corner = |x: f32, y: f32| DragPoint {
        x,
        y,
        smooth: false,
        ..Default::default()
    };
    let drawn = Flasher {
        height,
        is_visible: true,
        drag_points: vec![
            corner(left, top),
            corner(left, bottom),
            corner(right, bottom),
            corner(right, top),
        ],
        ..Default::default()
    };
    let mut flasher = vpw_table::flasher::build(&drawn, floor_with_lamp().playfield)
        .expect("four corners make a flasher");
    flasher.state.blend_mode = blend_mode;
    flasher.state.color = color;
    flasher.state.alpha = alpha;
    flasher
}

/// Layers that keep still are merged into one picture. Whatever happens next to
/// them, under them or between them, nobody can tell.
#[test]
fn still_layers_look_the_same_merged() {
    use vpw_table::flasher::BlendMode;
    let _others = gpu();
    let gpu = pollster::block_on(Offscreen::with_samples(W, H, Some(1)));
    let Ok(mut gpu) = gpu else { return };
    let mut scene = floor_with_lamp();
    scene.lights[0].falloff_radius = 700.0;
    let mut glass = scene.materials[0].clone();
    glass.name = "glass".into();
    glass.base_color = [0.7, 0.3, 0.2];
    glass.opacity = 0.5;
    glass.opacity_active = true;
    scene.materials.push(glass);
    let half = [-450.0, -450.0, 100.0, 450.0];
    scene.flashers = vec![
        flasher(
            [-450.0, -450.0, 450.0, 450.0],
            20.0,
            BlendMode::Painted,
            ([0.1, 0.3, 0.6], 40.0),
        ),
        flasher(
            [-400.0, -450.0, 450.0, 450.0],
            210.0,
            BlendMode::Painted,
            ([0.5, 0.4, 0.1], 30.0),
        ),
        flasher(half, 330.0, BlendMode::Add, ([1.0, 0.3, 0.1], 60.0)),
        flasher(
            [-450.0, -450.0, 450.0, 0.0],
            420.0,
            BlendMode::Absorb,
            ([0.1, 0.2, 0.1], 30.0),
        ),
    ];
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.upload_flashers(&scene);
    // Apart from each other: pictures only have the order of whole pieces.
    let places = [
        Vec3::new(-60.0, 0.0, 150.0),
        Vec3::new(40.0, 30.0, 370.0),
        Vec3::new(230.0, -190.0, 220.0),
    ];
    let mut parts = places.map(toy);
    for part in &mut parts[..2] {
        part.mesh.material = "glass".into();
        part.anim = vpw_table::animation::Animation::Primitive {
            index: 0,
            origin_z: 0.0,
            depth_mask: true,
            lamp_index: None,
        };
    }
    gpu.upload_dynamic(&scene, &parts);
    gpu.set_bloom(0.0);

    let ball =
        Mat4::from_translation(Vec3::new(-60.0, 0.0, 280.0)) * Mat4::from_scale(Vec3::splat(25.0));
    type Change<'a> = &'a dyn Fn(&mut Offscreen, bool);
    let flash = |index: usize, alpha: f32| {
        let state = scene.flashers[index].state.clone();
        move |gpu: &mut Offscreen, on: bool| {
            let mut state = state.clone();
            if on {
                state.alpha = alpha;
            }
            let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
            gpu.flashers.set_state(&device, &queue, index, &state, 1.0);
        }
    };
    let move_to = |piece: usize, at: Vec3| {
        move |gpu: &mut Offscreen, on: bool| {
            let at = if on { at } else { places[piece] };
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_part_transform(piece, toy_place(at));
        }
    };
    let faded = |opacity: f32| {
        let mut material = scene.materials[1].clone();
        material.opacity = opacity;
        material
    };
    let changes: [(&str, Change<'_>); 10] = [
        ("nothing", &|_, _| ()),
        ("the lamp goes out", &|gpu, on| {
            gpu.lights.set_state(0, if on { 0.0 } else { 1.0 }, 1.0);
        }),
        ("a ball between the layers", &|gpu, on| {
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_ball_transform(0, on.then_some(ball));
        }),
        ("a glass moves", &move_to(1, Vec3::new(-20.0, 90.0, 370.0))),
        (
            "what hides them moves",
            &move_to(2, Vec3::new(200.0, -150.0, 380.0)),
        ),
        ("a glass is hidden", &|gpu, on| {
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_part_visible(0, !on);
        }),
        ("the glass fades", &|gpu, on| {
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_material(&faded(if on { 0.15 } else { 0.5 }));
        }),
        ("the glass gets another color", &|gpu, on| {
            let mut material = faded(0.5);
            if on {
                material.base_color = [0.1, 0.8, 0.3];
            }
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            dynamic.set_material(&material);
        }),
        ("a flasher is dimmed", &flash(2, 20.0)),
        ("a flasher goes out", &flash(3, 0.0)),
    ];
    let frames = |gpu: &mut Offscreen, count: usize| {
        for _ in 1..count {
            gpu.render(&uploaded, &camera);
        }
        gpu.render(&uploaded, &camera)
    };
    // The light that comes through is refreshed every few frames.
    const REFRESHED: usize = 8;
    const SETTLED: usize = 100;
    let mut seen = Vec::new();
    for (what, change) in changes {
        change(&mut gpu, true);
        gpu.flat_on(&uploaded, &camera);
        let expected = frames(&mut gpu, REFRESHED);
        assert!(!gpu.flat_layers_merged(), "{what}: too early");

        change(&mut gpu, false);
        gpu.flat_on(&uploaded, &camera);
        frames(&mut gpu, SETTLED);
        assert!(gpu.flat_layers_merged(), "{what}: not merged");
        change(&mut gpu, true);
        let after = frames(&mut gpu, REFRESHED);
        // Then what changed is merged again in its place.
        let much_later = frames(&mut gpu, SETTLED);
        assert!(gpu.flat_layers_merged(), "{what}: not merged again");
        for (when, picture) in [("after", &after), ("much later", &much_later)] {
            let (mean, worst) = (
                mean_diff(&expected, picture),
                worst_diff(&expected, picture),
            );
            println!("{what}, {when}: {mean:.3}, {worst}");
            assert!(
                mean < 0.1 && worst <= 2,
                "{what}, {when}: {mean:.3}, {worst}"
            );
        }
        change(&mut gpu, false);
        seen.push(expected);
    }
    for (picture, (what, _)) in seen[1..].iter().zip(&changes[1..]) {
        assert!(worst_diff(&seen[0], picture) > 8, "{what} has to show");
    }
}

/// A square of light lying on the floor, as a baked table carries them.
fn light_layer(lamp: &str, at: Vec3) -> vpw_table::animation::AnimatedPart {
    let mut layer = toy(at);
    let corner = |x: f32, y: f32| Vertex {
        pos: [x, y, 0.0],
        normal: [0.0, 0.0, 1.0],
        uv: [0.5, 0.5],
    };
    layer.mesh.vertices = vec![
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    ];
    layer.mesh.indices = vec![0, 1, 2, 0, 2, 3];
    layer.mesh.additive = Some(vpw_table::geometry::Additive {
        color: [0.3, 0.2, 0.1],
        alpha: 1.0,
        light: Some(lamp.into()),
    });
    layer
}

/// The light a table brought baked comes from one picture a lamp, and nobody
/// can tell it from the layers themselves.
#[test]
fn baked_light_looks_the_same_from_a_picture() {
    let Some(mut gpu) = gpu() else { return };
    let scene = floor_with_lamp();
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    let layers = [
        light_layer("a", Vec3::new(-250.0, 0.0, 2.0)),
        light_layer("a", Vec3::new(-150.0, 150.0, 2.0)),
        light_layer("b", Vec3::new(200.0, 0.0, 2.0)),
        light_layer("a", Vec3::new(0.0, -250.0, 2.0)),
        toy(Vec3::new(250.0, 250.0, 100.0)),
    ];
    gpu.upload_dynamic(&scene, &layers);
    gpu.set_bloom(0.0);
    let parts = |gpu: &mut Offscreen, change: &dyn Fn(&mut vpw_render::dynamic::DynamicParts)| {
        change(gpu.dynamic.as_mut().expect("uploaded above"));
    };
    // One of a lamp's layers has a color of its own.
    parts(&mut gpu, &|d| d.set_part_tint(3, [0.1, 0.4, 0.9]));

    // The levels, where the last layer is, and how many are pictures then.
    let origin = Vec3::new(0.0, -250.0, 2.0);
    let moments = [
        ([1.0, 1.0], origin, 4),
        ([0.5, 1.0], origin, 4),
        ([0.0, 0.7], origin, 4),
        ([1.0, 0.3], Vec3::new(50.0, -200.0, 2.0), 3),
    ];
    let mut frames = |flat: bool| {
        parts(&mut gpu, &|d| d.set_part_transform(3, toy_place(origin)));
        if flat {
            gpu.flat_on(&uploaded, &camera);
        }
        moments.map(|([a, b], at, pictured)| {
            parts(&mut gpu, &|d| {
                [a, a, b, a]
                    .into_iter()
                    .enumerate()
                    .for_each(|(layer, level)| d.set_layer_level(layer, level));
                d.set_part_transform(3, toy_place(at));
            });
            let picture = gpu.render(&uploaded, &camera);
            if flat {
                assert_eq!(gpu.flat_pictured_light(), pictured);
            }
            picture
        })
    };
    let real = frames(false);
    let flat = frames(true);
    gpu.flat_off();
    gpu.dynamic = None;
    assert!(mean_diff(&real[0], &real[2]) > 0.5, "the light is in shot");
    for (moment, (real, flat)) in real.iter().zip(&flat).enumerate() {
        let diff = mean_diff(real, flat);
        assert!(diff < 0.5, "moment {moment}: mean difference {diff:.3}");
    }
}

/// Light is pictured too where balls could throw shadows through it and do not,
/// and where it only touches a piece that can move.
#[test]
fn light_without_ball_shadows_is_pictured() {
    let Some(mut gpu) = gpu() else { return };
    let mut scene = floor_with_lamp();
    let mut shadowed = light_layer("a", Vec3::new(-250.0, 0.0, 2.0));
    shadowed.mesh.name = "under the balls".into();
    scene.effects.surfaces.insert(
        shadowed.mesh.name.clone(),
        vpw_table::geometry::ProbeSurface {
            shadow_light: [-250.0, 0.0, 200.0, 10.0],
            ..Default::default()
        },
    );
    let piece = toy(Vec3::new(250.0, 0.0, 2.0));
    let corner = piece.mesh.vertices[0];
    let mut touching = light_layer("b", Vec3::new(250.0, 0.0, 2.0));
    let mut on_piece = touching.clone();
    touching
        .mesh
        .vertices
        .extend([touching.mesh.vertices[0]; 20]);
    touching.mesh.vertices.push(corner);
    on_piece.mesh.vertices.fill(corner);
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.upload_dynamic(&scene, &[shadowed, touching, on_piece, piece]);
    for (ball_shadows, pictured) in [(true, 1), (false, 2)] {
        gpu.pipeline.ball_shadows = ball_shadows;
        gpu.flat_on(&uploaded, &camera);
        gpu.render(&uploaded, &camera);
        assert_eq!(gpu.flat_pictured_light(), pictured);
    }
    gpu.pipeline.ball_shadows = true;
    gpu.flat_off();
    gpu.dynamic = None;
}

/// Light on a piece that could move comes from a picture of its own while both
/// keep still, behind what is in front of it, at any level and color.
#[test]
fn light_on_a_still_piece_looks_the_same_from_a_picture() {
    let _others = gpu();
    let gpu = pollster::block_on(Offscreen::with_samples(W, H, Some(1)));
    let Ok(mut gpu) = gpu else { return };
    let scene = floor_with_lamp();
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    let at = Vec3::new(-100.0, 0.0, 60.0);
    // One layer is a copy of the piece, the other wider than what hides it.
    let mut on_piece = toy(at);
    on_piece.mesh.additive = light_layer("a", at).mesh.additive;
    let mut behind = light_layer("b", at);
    let corner = toy(at).mesh.vertices[0];
    behind.mesh.vertices.extend([corner; 4]);
    gpu.upload_dynamic(&scene, &[toy(at), on_piece, behind, toy(at)]);
    gpu.set_bloom(0.0);
    let below = |at: Vec3| at - Vec3::new(0.0, 0.0, 50.0);
    let hiding = Vec3::new(-60.0, 40.0, 200.0);
    let moments = [
        (at, hiding, [1.0, 1.0], [0.3, 0.2, 0.1]),
        (at, hiding, [0.4, 0.9], [0.3, 0.2, 0.1]),
        (at, hiding, [0.0, 1.0], [0.3, 0.2, 0.1]),
        (at, hiding, [1.0, 0.5], [0.1, 0.4, 0.9]),
        (
            at,
            Vec3::new(-140.0, -40.0, 200.0),
            [1.0, 1.0],
            [0.3, 0.2, 0.1],
        ),
        (
            Vec3::new(120.0, 60.0, 60.0),
            hiding,
            [1.0, 1.0],
            [0.3, 0.2, 0.1],
        ),
    ];
    let mut frames = |pictured: bool| {
        moments.map(|(at, hiding, levels, color)| {
            let dynamic = gpu.dynamic.as_mut().expect("uploaded above");
            for (part, to) in [(0, at), (1, at), (2, below(at)), (3, hiding)] {
                dynamic.set_part_transform(part, toy_place(to));
            }
            dynamic.set_part_tint(1, color);
            for (part, level) in [(1, levels[0]), (2, levels[1])] {
                dynamic.set_layer_level(part, level);
            }
            // Starting over, nothing has kept still yet.
            gpu.flat_on(&uploaded, &camera);
            for _ in 0..if pictured { 60 } else { 0 } {
                gpu.render(&uploaded, &camera);
            }
            let picture = gpu.render(&uploaded, &camera);
            let lit = levels.iter().filter(|&&level| level > 0.0).count();
            let expected = if pictured { lit } else { 0 };
            assert_eq!(gpu.flat_pictured_light(), expected);
            picture
        })
    };
    let live = frames(false);
    let pictured = frames(true);
    gpu.flat_off();
    gpu.dynamic = None;
    assert!(mean_diff(&live[0], &live[2]) > 0.05, "the light is in shot");
    for (moment, (live, pictured)) in live.iter().zip(&pictured).enumerate() {
        // The picture has smooth edges, and is the same everywhere else.
        let differs = |x: u32, y: u32| {
            let at = ((y * W + x) * 4) as usize;
            worst_diff(&live[at..at + 4], &pictured[at..at + 4]) > 2
        };
        let inside = (1..H - 2).flat_map(|y| (1..W - 2).map(move |x| (x, y)));
        let whole_blocks = inside
            .filter(|&(x, y)| (0..16).all(|i| differs(x + i % 4 - 1, y + i / 4 - 1)))
            .count();
        assert_eq!(whole_blocks, 0, "moment {moment}: more than edges differ");
        let off = mean_diff(live, pictured);
        assert!(off < 0.1, "moment {moment}: {off} off on average");
    }
}

/// Every lamp has its own place in the atlas.
#[test]
fn two_lamps_switch_on_their_own() {
    let Some(mut gpu) = gpu() else { return };
    let mut scene = floor_with_lamp();
    let mut lamps = Vec::new();
    for (index, x) in [-350.0, 350.0].into_iter().enumerate() {
        let mut lamp = scene.lights[0].clone();
        lamp.name = format!("Lamp{index}");
        lamp.center.x = x;
        lamp.vertices.iter_mut().for_each(|vertex| vertex[0] += x);
        lamps.push(lamp);
    }
    scene.lights = lamps;
    let camera = top_down();
    let uploaded = gpu.upload(&scene);
    gpu.upload_lights(&scene);
    gpu.set_bloom(0.0);
    let mut frames = |flat: bool| {
        if flat {
            gpu.flat_on(&uploaded, &camera);
        }
        [(1.0, 0.0), (0.0, 1.0)].map(|(left, right)| {
            gpu.lights.set_state(0, left, 1.0);
            gpu.lights.set_state(1, right, 1.0);
            gpu.render(&uploaded, &camera)
        })
    };
    let real = frames(false);
    let flat = frames(true);
    gpu.flat_off();
    assert!(mean_diff(&real[0], &real[1]) > 1.0, "the lamps must matter");
    for (real, flat) in real.iter().zip(&flat) {
        let diff = mean_diff(real, flat);
        assert!(diff < 0.5, "mean difference {diff:.3}");
    }
}
