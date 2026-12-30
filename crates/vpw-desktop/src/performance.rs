//! Which picture quality a computer starts with.

use std::str::FromStr;

use vpw_ui::graphics::Graphics;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Standard,
    /// Gives up every optional pass. The GPU of a Raspberry Pi is short of
    /// both fill rate and memory bandwidth.
    RaspberryPi,
}

impl Profile {
    /// The profile made for this computer.
    pub fn detect() -> Self {
        let model = std::fs::read_to_string("/proc/device-tree/model").unwrap_or_default();
        Self::for_model(&model)
    }

    fn for_model(model: &str) -> Self {
        if model.starts_with("Raspberry Pi") {
            Self::RaspberryPi
        } else {
            Self::Standard
        }
    }

    /// The full resolution, and otherwise the same choices as the Raspberry Pi
    /// profile of Recalbox makes for Visual Pinball: no ambient occlusion, no
    /// live reflections and no bloom. Traced light and shadows cost a pass
    /// as well.
    pub fn graphics(self) -> Graphics {
        match self {
            Self::Standard => Graphics::HIGH,
            Self::RaspberryPi => Graphics {
                resolution: 100,
                ..Graphics::LOW
            },
        }
    }

    /// Whether the fixed parts of the table are drawn once and kept, which is
    /// how Visual Pinball holds its frame rate there.
    pub fn flat(self) -> bool {
        self == Self::RaspberryPi
    }

    /// Whether slow frames lower the resolution. A change of resolution makes
    /// the flat renderer start over, which is slower still.
    pub fn adaptive_resolution(self) -> bool {
        self == Self::Standard
    }

    pub fn multisampling(self) -> bool {
        self == Self::Standard
    }

    /// Its GPU shares a small and slow memory with everything else.
    pub fn compressed_pictures(self) -> bool {
        self == Self::RaspberryPi
    }

    /// Without multisampling, artwork drawn small crawls and looks jagged.
    pub fn mipmaps(self) -> bool {
        self == Self::RaspberryPi
    }

    /// Every pixel is written to that memory and read back.
    pub fn compact_color(self) -> bool {
        self == Self::RaspberryPi
    }

    /// The widest a video plays on the head of the machine, in pixels. The
    /// score panel shows it about 530 wide on a 1920x1080 screen.
    pub fn head_video_width(self) -> u32 {
        match self {
            Self::Standard => vpw_table::backglass::ART_WIDTH,
            Self::RaspberryPi => 528,
        }
    }

    /// Shows a late frame at once rather than at the next refresh, which would
    /// halve the frame rate.
    pub fn adaptive_sync(self) -> bool {
        self == Self::RaspberryPi
    }
}

impl FromStr for Profile {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        match name {
            "auto" => Ok(Self::detect()),
            "standard" => Ok(Self::Standard),
            "raspberry-pi" => Ok(Self::RaspberryPi),
            _ => Err(format!("unknown profile '{name}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raspberry_pi_is_recognised_by_its_model() {
        let pi = Profile::for_model("Raspberry Pi 5 Model B Rev 1.0\0");
        assert_eq!(pi, Profile::RaspberryPi);
        assert_eq!(Profile::for_model(""), Profile::Standard);
        assert!(!pi.multisampling() && pi.compressed_pictures() && !pi.graphics().bloom);
        assert_eq!("raspberry-pi".parse(), Ok(pi));
        assert!("fast".parse::<Profile>().is_err());
    }
}
