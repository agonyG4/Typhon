//! The agent's own pointer: an arrow the compositor draws over the scene where
//! the agent is acting, so the user sees it move without losing their cursor.
//!
//! It is appended to the frame's surface list after everything else, which
//! leaves damage, output translation and presentation to the ordinary path. It
//! exists for the renderer only: no client, hit test or window list sees it.

use std::num::NonZeroU64;

use super::*;
use crate::render_backend::buffer::{BufferSize, CommittedSurfaceBuffer};

/// Surface and scene node identities no allocator reaches.
pub const AGENT_POINTER_SURFACE_ID: u32 = u32::MAX;
const AGENT_POINTER_SCENE_NODE: NonZeroU64 = NonZeroU64::MAX;

/// Logical size of the sprite and the arrow tip inside it.
const SPRITE_SIZE: u32 = 44;
const HOTSPOT: i32 = 14;
/// Pixels per logical unit, so the sprite stays sharp on scaled outputs.
const SPRITE_SCALE: u32 = 2;
/// The arrow relative to its tip, in logical units.
const ARROW: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 22.0),
    (5.5, 17.0),
    (9.5, 26.0),
    (14.0, 24.0),
    (10.0, 15.5),
    (17.0, 15.5),
];
const ARROW_FILL: [f32; 3] = [217.0, 119.0, 87.0];
const OUTLINE_WIDTH: f32 = 1.8;
const RING_RADIUS: f32 = 11.0;
const RING_WIDTH: f32 = 2.2;

const MIN_MOVE_NS: u64 = 150_000_000;
const MAX_MOVE_NS: u64 = 450_000_000;
const MOVE_NS_PER_PIXEL: u64 = 350_000;
const PRESS_NS: u64 = 350_000_000;
/// How long the pointer stays after the last action.
const LINGER_NS: u64 = 6_000_000_000;
/// Tick spacing while the pointer is moving.
const STEP_NS: u64 = 6_000_000;

#[derive(Debug, Clone, Copy)]
struct Track {
    from: (f64, f64),
    to: (f64, f64),
    start_ns: u64,
    duration_ns: u64,
    pressed_from_ns: u64,
    pressed_until_ns: u64,
    hide_at_ns: u64,
}

impl Track {
    fn position(&self, now_ns: u64) -> (f64, f64) {
        if self.duration_ns == 0 {
            return self.to;
        }
        let t = now_ns.saturating_sub(self.start_ns) as f64 / self.duration_ns as f64;
        let t = t.clamp(0.0, 1.0);
        // Ease in and out, like a hand starting and settling.
        let eased = if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
        };
        (
            self.from.0 + (self.to.0 - self.from.0) * eased,
            self.from.1 + (self.to.1 - self.from.1) * eased,
        )
    }

    fn pressed(&self, now_ns: u64) -> bool {
        (self.pressed_from_ns..self.pressed_until_ns).contains(&now_ns)
    }

    fn frame(&self, now_ns: u64) -> Frame {
        let (x, y) = self.position(now_ns);
        Frame {
            x: x.round() as i32,
            y: y.round() as i32,
            pressed: self.pressed(now_ns),
        }
    }

    /// When the drawn frame may next differ.
    fn next_change_ns(&self, now_ns: u64) -> u64 {
        let arrival = self.start_ns.saturating_add(self.duration_ns);
        if now_ns < arrival {
            return now_ns.saturating_add(STEP_NS).min(arrival);
        }
        [self.pressed_from_ns, self.pressed_until_ns, self.hide_at_ns]
            .into_iter()
            .filter(|at| *at > now_ns)
            .min()
            .unwrap_or(self.hide_at_ns)
    }
}

/// What the current frame shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    x: i32,
    y: i32,
    pressed: bool,
}

#[derive(Debug, Default)]
pub(super) struct AgentPointer {
    track: Option<Track>,
    frame: Option<Frame>,
    next_tick_ns: Option<u64>,
    /// Idle and pressed images, built on first use.
    sprites: Option<[CommittedSurfaceBuffer; 2]>,
    /// Bumped whenever the sprite changes, so its texture is uploaded again.
    sprite_commit: u64,
}

impl CompositorState {
    /// Sends the pointer to `target`, then to `drag_to` while pressed. Returns
    /// how long until it reaches `target`.
    pub(super) fn agent_pointer_move(
        &mut self,
        target: (f64, f64),
        now_ns: u64,
        press: bool,
        drag_to: Option<(f64, f64)>,
    ) -> u64 {
        if self.agent_pointer.sprites.is_none() && !self.agent_pointer_build_sprites() {
            return 0;
        }
        let from = match self.agent_pointer.track {
            Some(track) => track.position(now_ns),
            None => (target.0 + 90.0, target.1 + 70.0),
        };
        let (start, to) = match drag_to {
            Some(to) => (target, to),
            None => (from, target),
        };
        let distance = (to.0 - start.0).hypot(to.1 - start.1);
        let duration_ns = if distance < 1.0 {
            0
        } else {
            MIN_MOVE_NS
                .saturating_add(distance as u64 * MOVE_NS_PER_PIXEL)
                .min(MAX_MOVE_NS)
        };
        let arrival = now_ns.saturating_add(duration_ns);
        let (pressed_from_ns, pressed_until_ns) = match (drag_to, press) {
            (Some(_), _) => (now_ns, arrival),
            (None, true) => (arrival, arrival.saturating_add(PRESS_NS)),
            (None, false) => (0, 0),
        };
        self.agent_pointer.track = Some(Track {
            from: start,
            to,
            start_ns: now_ns,
            duration_ns,
            pressed_from_ns,
            pressed_until_ns,
            hide_at_ns: arrival.saturating_add(LINGER_NS),
        });
        self.agent_pointer_tick(now_ns);
        duration_ns
    }

    /// Removes the pointer at once. Returns whether the frame changed.
    pub(super) fn agent_pointer_hide(&mut self) -> bool {
        self.agent_pointer.track = None;
        self.agent_pointer.next_tick_ns = None;
        let was_visible = self.agent_pointer.frame.take().is_some();
        if was_visible {
            self.advance_render_generation(RenderGenerationCause::SurfacePlacement);
        }
        was_visible
    }

    pub(super) fn agent_pointer_deadline_ns(&self) -> Option<u64> {
        self.agent_pointer.next_tick_ns
    }

    /// Advances the animation. Returns whether the frame changed.
    pub(super) fn agent_pointer_tick(&mut self, now_ns: u64) -> bool {
        let Some(track) = self.agent_pointer.track else {
            return false;
        };
        if now_ns >= track.hide_at_ns || self.session_lock.hides_content() {
            return self.agent_pointer_hide();
        }
        self.agent_pointer.next_tick_ns = Some(track.next_change_ns(now_ns));
        let frame = track.frame(now_ns);
        if self.agent_pointer.frame == Some(frame) {
            return false;
        }
        if self.agent_pointer.frame.map(|previous| previous.pressed) != Some(frame.pressed) {
            self.agent_pointer.sprite_commit += 1;
            // With a journal the renderer keeps the uploaded texture until the
            // image changes, instead of uploading it on every frame.
            self.surface_damage_journals
                .entry(AGENT_POINTER_SURFACE_ID)
                .or_insert_with(|| SurfaceDamageJournal::new(4))
                .record(
                    RenderableSurfaceDamage::Full,
                    SPRITE_SIZE * SPRITE_SCALE,
                    SPRITE_SIZE * SPRITE_SCALE,
                );
        }
        self.agent_pointer.frame = Some(frame);
        self.advance_render_generation(RenderGenerationCause::SurfacePlacement);
        true
    }

    pub(super) fn agent_pointer_visible(&self) -> bool {
        self.agent_pointer.frame.is_some()
    }

    fn agent_pointer_surface(&self) -> Option<RenderableSurface> {
        // Checked here too: the session can lock between two ticks.
        if self.session_lock.hides_content() {
            return None;
        }
        let frame = self.agent_pointer.frame?;
        let buffer = self.agent_pointer.sprites.as_ref()?[usize::from(frame.pressed)].clone();
        let sequence = self.agent_pointer.sprite_commit;
        Some(RenderableSurface {
            surface_id: AGENT_POINTER_SURFACE_ID,
            alpha_multiplier: u32::MAX,
            x: 0,
            y: 0,
            width: SPRITE_SIZE,
            height: SPRITE_SIZE,
            placement: SurfacePlacement::absolute_root_at(frame.x - HOTSPOT, frame.y - HOTSPOT),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: sequence,
            commit_sequence: SurfaceCommitSequence(sequence),
            buffer,
            buffer_scale: SPRITE_SCALE,
            buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
            viewport_source: None,
            viewport_destination: None,
            #[cfg(not(test))]
            opaque_region: SurfaceOpaqueRegion::default(),
            // The press ring changes without the sprite moving. It is small
            // enough to repaint whole.
            damage: RenderableSurfaceDamage::Full,
        })
    }

    fn agent_pointer_build_sprites(&mut self) -> bool {
        let size = BufferSize {
            width: SPRITE_SIZE * SPRITE_SCALE,
            height: SPRITE_SIZE * SPRITE_SCALE,
        };
        let (Some(idle), Some(pressed)) = (
            self.allocate_buffer_identity(),
            self.allocate_buffer_identity(),
        ) else {
            return false;
        };
        self.agent_pointer.sprites = Some([
            CommittedSurfaceBuffer::shm_snapshot(idle, size, sprite_pixels(false)),
            CommittedSurfaceBuffer::shm_snapshot(pressed, size, sprite_pixels(true)),
        ]);
        true
    }
}

impl OwnCompositorServer {
    /// Puts the pointer somewhere without a granted client, for scene tests.
    #[doc(hidden)]
    pub fn show_agent_pointer_for_test(&mut self, x: f64, y: f64, now_ns: u64) {
        self.state.agent_pointer_move((x, y), now_ns, false, None);
    }

    /// The pointer to draw above the scene, in global logical coordinates.
    pub fn agent_pointer_overlay(&self) -> Option<(RenderableSurface, SceneNodeId)> {
        Some((
            self.state.agent_pointer_surface()?,
            SceneNodeId::new(AGENT_POINTER_SCENE_NODE),
        ))
    }
}

/// Signed distance from `point` to the arrow outline, negative inside.
fn arrow_distance(point: (f32, f32)) -> f32 {
    let mut inside = false;
    let mut distance = f32::MAX;
    for (index, &a) in ARROW.iter().enumerate() {
        let b = ARROW[(index + 1) % ARROW.len()];
        let edge = (b.0 - a.0, b.1 - a.1);
        let to_point = (point.0 - a.0, point.1 - a.1);
        let t = ((to_point.0 * edge.0 + to_point.1 * edge.1) / (edge.0 * edge.0 + edge.1 * edge.1))
            .clamp(0.0, 1.0);
        distance = distance.min((to_point.0 - edge.0 * t).hypot(to_point.1 - edge.1 * t));
        if (a.1 > point.1) != (b.1 > point.1)
            && point.0 < a.0 + (point.1 - a.1) / (b.1 - a.1) * (b.0 - a.0)
        {
            inside = !inside;
        }
    }
    if inside { -distance } else { distance }
}

/// Premultiplied `0xAARRGGBB` pixels of the sprite.
fn sprite_pixels(pressed: bool) -> Vec<u32> {
    let side = SPRITE_SIZE * SPRITE_SCALE;
    let pixel = 1.0 / SPRITE_SCALE as f32;
    // Coverage of an edge at signed distance `distance`, antialiased.
    let coverage = |distance: f32| (0.5 - distance / pixel).clamp(0.0, 1.0);
    let mut pixels = Vec::with_capacity((side * side) as usize);
    for row in 0..side {
        for column in 0..side {
            let point = (
                (column as f32 + 0.5) * pixel - HOTSPOT as f32,
                (row as f32 + 0.5) * pixel - HOTSPOT as f32,
            );
            let distance = arrow_distance(point);
            // Layers from the bottom: press ring, white outline, fill.
            let ring = if pressed {
                coverage((point.0.hypot(point.1) - RING_RADIUS).abs() - RING_WIDTH / 2.0) * 0.85
            } else {
                0.0
            };
            let mut color = ARROW_FILL.map(|channel| channel * ring);
            let mut alpha = ring;
            for (layer, paint) in [
                (coverage(distance - OUTLINE_WIDTH), [255.0; 3]),
                (coverage(distance), ARROW_FILL),
            ] {
                for (channel, value) in color.iter_mut().zip(paint) {
                    *channel = value * layer + *channel * (1.0 - layer);
                }
                alpha = layer + alpha * (1.0 - layer);
            }
            let byte = |value: f32| value.round().clamp(0.0, 255.0) as u32;
            pixels.push(
                byte(alpha * 255.0) << 24
                    | byte(color[0]) << 16
                    | byte(color[1]) << 8
                    | byte(color[2]),
            );
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track {
            from: (0.0, 0.0),
            to: (100.0, 50.0),
            start_ns: 1_000,
            duration_ns: 100_000_000,
            pressed_from_ns: 100_001_000,
            pressed_until_ns: 280_001_000,
            hide_at_ns: 6_000_000_000,
        }
    }

    #[test]
    fn the_pointer_eases_from_start_to_target() {
        let track = track();
        assert_eq!(track.position(0), (0.0, 0.0));
        assert_eq!(track.position(50_001_000), (50.0, 25.0));
        assert_eq!(track.position(u64::MAX), (100.0, 50.0));
    }

    #[test]
    fn the_press_shows_on_arrival_and_ends() {
        let track = track();
        assert!(!track.pressed(50_000_000));
        assert!(track.pressed(100_001_000));
        assert!(!track.pressed(280_001_000));
    }

    #[test]
    fn a_resting_pointer_wakes_only_for_its_next_change() {
        let track = track();
        assert_eq!(track.next_change_ns(1_000), 1_000 + STEP_NS);
        assert_eq!(track.next_change_ns(100_001_000), 280_001_000);
        assert_eq!(track.next_change_ns(280_001_000), 6_000_000_000);
    }

    #[test]
    fn the_sprite_is_clear_at_its_corners_and_solid_in_the_arrow() {
        let side = (SPRITE_SIZE * SPRITE_SCALE) as usize;
        let idle = sprite_pixels(false);
        assert_eq!(idle.len(), side * side);
        assert_eq!(idle[0], 0);
        let tip = (HOTSPOT * SPRITE_SCALE as i32) as usize;
        assert_eq!(idle[(tip + 20) * side + tip + 6] >> 24, 255);
        // The ring is only there while pressing, left of the tip.
        let ring = tip * side + tip - (RING_RADIUS as u32 * SPRITE_SCALE) as usize;
        assert_eq!(idle[ring], 0);
        assert!(sprite_pixels(true)[ring] >> 24 > 128);
    }
}
