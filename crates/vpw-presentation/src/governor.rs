//! Holding the frame rate by giving up resolution, and taking it back.

use vpw_render::TableRenderer;

/// The rungs of the quality ladder, as fractions of the canvas size.
///
/// The first step down costs no pixels at all: it turns the playfield's
/// reflection probe off (see [`QualityGovernor::apply`]). The probe is a second
/// pass over the whole table's geometry, and on a tile-based mobile GPU —
/// which walks every triangle twice, once to bin and once to draw — it is
/// the single most expensive thing on the ladder while being the least
/// visible: a machine on a Snapdragon was geometry-bound, and shrinking the
/// picture was costing sharpness without buying frames. Losing the mirror
/// under the ball is the better first trade everywhere.
///
/// From there the payoff is quadratic: the bottom rung draws sixteen percent
/// of the pixels the top one does, which is the difference between fourteen
/// frames a second on an integrated GPU and sixty. The composite stretches
/// the smaller picture over the canvas, and a moving pinball hides the
/// softness far better than it hides a slideshow.
const SCALES: [f32; 6] = [1.0, 1.0, 0.85, 0.7, 0.55, 0.4];

/// Decides, once a second, which rung of the ladder the renderer stands on.
pub struct QualityGovernor {
    /// Which rung of [`SCALES`] the renderer is on. See [`QualityGovernor::judge`].
    tier: usize,
    /// Seconds spent comfortably under budget, before daring to climb.
    calm: u32,
    /// The fps a step-down was taken at, when that step was taken on the
    /// fps signal and still awaits judgement. See [`QualityGovernor::judge`].
    judging: Option<f64>,
    /// Seconds the governor sits out after concluding the display, not the
    /// GPU, is what limits the rate.
    frozen: u32,
    /// Seconds since the last climb, saturating. A climb that is followed
    /// within a few seconds by a drop is a climb that should not have been
    /// tried, and trying it again every few seconds is a screen that blinks.
    climbed_ago: u32,
    /// Seconds left of the no-climbing sentence handed down when a climb
    /// bounced. The ladder has found its level; let it stand.
    climb_lockout: u32,
    /// Whether the governor runs at all. Off, the resolution is the
    /// player's to choose and the ladder stands at full; some players would
    /// rather have a slow sharp picture than a fast soft one, and that is
    /// their call to make.
    pub adaptive: bool,
}

impl Default for QualityGovernor {
    fn default() -> Self {
        Self {
            tier: 0,
            calm: 0,
            judging: None,
            frozen: 0,
            climbed_ago: u32::MAX,
            climb_lockout: 0,
            adaptive: true,
        }
    }
}

impl QualityGovernor {
    /// The current rung: 0 is everything on at full resolution.
    pub fn tier(&self) -> usize {
        self.tier
    }

    /// Holds the ladder at one rung, whatever the evidence says.
    pub fn pin(&mut self, renderer: &mut TableRenderer, tier: usize) {
        let tier = tier.min(SCALES.len() - 1);
        if tier != self.tier {
            self.tier = tier;
            log::trace!("pinned to {:.0}% resolution", SCALES[tier] * 100.0);
            self.apply(renderer);
        }
    }

    /// Climbs straight back to the top rung.
    pub fn return_to_full(&mut self, renderer: &mut TableRenderer) {
        if self.tier != 0 {
            self.tier = 0;
            self.calm = 0;
            self.judging = None;
            self.apply(renderer);
        }
    }

    /// Forgets every past verdict, for when the graphics settings change.
    pub fn restart(&mut self, renderer: &mut TableRenderer) {
        self.tier = 0;
        self.frozen = 0;
        self.climb_lockout = 0;
        self.calm = 0;
        self.judging = None;
        self.apply(renderer);
    }

    /// Trades pixels for frames, once a second, on the evidence.
    ///
    /// The render average is the number that matters: fps saturates at the
    /// display's refresh and physics runs on its own clock, so only the
    /// render half says whether the GPU is drowning. Over budget it steps
    /// down a rung of [`SCALES`] immediately — a slideshow is the worst
    /// picture quality there is — and it climbs back one rung only after
    /// three comfortable seconds, so a table that sits at the edge does not
    /// shimmer between sizes.
    ///
    /// `render_ms` is the cost of encoding a frame. A host whose render call
    /// also waits for the display passes zero, and the frame rate decides.
    pub fn judge(&mut self, renderer: &mut TableRenderer, render_ms: f64, fps: f64) {
        if !self.adaptive {
            return;
        }
        // Two-thirds of a sixty-hertz frame: the render is not the frame's
        // only tenant, and a budget that spends all sixteen milliseconds on
        // drawing leaves nothing for the physics and the browser.
        const OVER_MS: f64 = 11.0;
        const UNDER_MS: f64 = 5.0;
        // The fps thresholds are the second signal, and the one that matters
        // on a weak GPU: `render_ms` is the cost of *encoding* the frame,
        // and a queue submitted in two milliseconds can still take the GPU
        // thirty to draw — which shows up nowhere but the frame rate.
        const SLOW_FPS: f64 = 50.0;
        const COMFY_FPS: f64 = 57.0;

        if self.frozen > 0 {
            self.frozen -= 1;
            return;
        }
        self.climbed_ago = self.climbed_ago.saturating_add(1);
        self.climb_lockout = self.climb_lockout.saturating_sub(1);
        let avg = render_ms;

        // Judgement on the previous fps-driven step: if pixels came off and
        // no frames came back while the encode stayed cheap, the limit is
        // the display's refresh, not the GPU — put the pixels back and stop
        // pestering a machine that was never the problem.
        if let Some(before) = self.judging.take()
            && fps < before + 3.0
            && avg < UNDER_MS
            && self.tier > 0
        {
            self.tier -= 1;
            log::trace!(
                "no frames gained: back to {:.0}% and standing down for a minute",
                SCALES[self.tier] * 100.0
            );
            self.apply(renderer);
            self.frozen = 60;
            return;
        }

        let slow = avg > OVER_MS || (fps > 1.0 && fps < SLOW_FPS);
        let comfy = avg < UNDER_MS && fps > COMFY_FPS;
        if slow && self.tier + 1 < SCALES.len() {
            self.tier += 1;
            self.calm = 0;
            if avg <= OVER_MS {
                self.judging = Some(fps);
            }
            // A drop right after a climb convicts the climb: this rung was
            // tried and did not hold, and every retry is a visible blink —
            // the surface reconfigures with the canvas. No climbing for a
            // good while; the ladder has found its level.
            if self.climbed_ago <= 5 {
                self.climb_lockout = 300;
                log::trace!("that resolution did not hold; staying down for a while");
            }
            log::trace!(
                "{fps:.0} fps, render {avg:.1} ms: dropping to {:.0}% resolution",
                SCALES[self.tier] * 100.0
            );
            self.apply(renderer);
        } else if comfy && self.tier > 0 && self.climb_lockout == 0 {
            self.calm += 1;
            // Ten comfortable seconds, not three: every transition is a
            // surface reconfigure the player sees as a blink, so the climb
            // has to be worth the flash.
            if self.calm >= 10 {
                self.tier -= 1;
                self.calm = 0;
                self.climbed_ago = 0;
                log::trace!(
                    "{fps:.0} fps, render {avg:.1} ms: back up to {:.0}% resolution",
                    SCALES[self.tier] * 100.0
                );
                self.apply(renderer);
            }
        } else {
            self.calm = 0;
        }
    }

    /// Puts the new rung into effect, inside the renderer: the scene buffers
    /// shrink and the composite stretches them back over a surface that
    /// never changes — a scale change used to resize the canvas, and every
    /// resize reconfigured the surface, which the player saw as a blink.
    /// From the third rung down the playfield's reflection probe goes too:
    /// it is a second pass over the whole scene, and its vertex work is the
    /// cost that fewer pixels cannot shrink.
    fn apply(&self, renderer: &mut TableRenderer) {
        // The probe goes first and comes back last: its vertex work is the
        // cost fewer pixels cannot shrink, and its absence is the softest
        // loss on the ladder. See [`SCALES`].
        renderer.set_reflection_enabled(self.tier == 0);
        let ceiling = f32::from(renderer.graphics().resolution) / 100.0;
        renderer.set_render_scale((ceiling * SCALES[self.tier]).max(0.4));
    }
}
