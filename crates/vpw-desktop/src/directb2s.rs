//! Reading a `.directb2s` file: XML with every picture inlined as base64.
//!
//! A few attributes are wanted out of tens of megabytes, so the elements that
//! carry them are looked up directly.

use std::ops::Range;

use base64::Engine as _;
use image::RgbaImage;

/// What the machine switches a lamp of the backglass with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LampDriver {
    Lamp(u8),
    Solenoid(u8),
    /// A general illumination string, counted from one.
    IlluminationString(u8),
    /// Not wired to the machine: always lit.
    Always,
}

/// A lamp behind the glass: a picture shown over the artwork while it is lit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bulb<'a> {
    pub driver: LampDriver,
    /// Lit while its driver is off.
    pub inverted: bool,
    /// Lit before its driver has done anything.
    pub initially_lit: bool,
    /// In pixels of the artwork at its original size.
    pub columns: Range<u32>,
    pub rows: Range<u32>,
    encoded: &'a [u8],
}

impl Bulb<'_> {
    pub fn picture(&self) -> Option<RgbaImage> {
        decode(self.encoded)
    }
}

/// The main picture, at its original size.
pub fn artwork(file: &[u8]) -> Option<RgbaImage> {
    let element = elements(file, b"<BackglassImage ").next()?;
    decode(element.value("Value")?)
}

/// `GrillHeight`: how many rows of the picture, from the bottom, are speakers.
pub fn speaker_panel_height(file: &[u8]) -> Option<u32> {
    elements(file, b"<GrillHeight ").next()?.number("Value")
}

/// The lamps that can ever light, in the order they are drawn.
///
/// Those left out are off until a script or an animation asks for them, which
/// this player does not do.
pub fn bulbs(file: &[u8]) -> impl Iterator<Item = Bulb<'_>> {
    elements(file, b"<Bulb ").filter_map(|element| bulb(&element))
}

fn bulb<'a>(element: &Element<'a>) -> Option<Bulb<'a>> {
    /// Lamps of the "fantasy" variant, which replaces the authentic one.
    const FANTASY_ONLY: u32 = 2;
    let on_glass = element.value("Parent") == Some(b"Backglass");
    if !on_glass
        || element.number("Visible") == Some(0)
        || element.number("DualMode") == Some(FANTASY_ONLY)
    {
        return None;
    }
    let number = element
        .number("RomID")
        .and_then(|id| u8::try_from(id).ok())
        .filter(|id| *id > 0);
    let driver = match (element.number("RomIDType").unwrap_or(0), number) {
        (1, Some(number)) => LampDriver::Lamp(number),
        (2, Some(number)) => LampDriver::Solenoid(number),
        (3, Some(number)) => LampDriver::IlluminationString(number),
        (0, _) | (_, None) if element.number("InitialState") == Some(1) => LampDriver::Always,
        _ => return None,
    };
    let initially_lit = element.number("InitialState") == Some(1);
    let span = |start: u32, length: u32| Some(start..start.checked_add(length)?);
    Some(Bulb {
        driver,
        initially_lit,
        inverted: driver != LampDriver::Always && element.number("RomInverted") == Some(1),
        columns: span(element.number("LocX")?, element.number("Width")?)?,
        rows: span(element.number("LocY")?, element.number("Height")?)?,
        encoded: element.value("Image")?,
    })
}

struct Element<'a> {
    attributes: Vec<(&'a [u8], &'a [u8])>,
}

impl<'a> Element<'a> {
    /// Reads `name="value"` pairs up to the end of the tag.
    fn read(mut text: &'a [u8]) -> Self {
        let mut attributes = Vec::new();
        loop {
            text = text.trim_ascii_start();
            let Some(equals) = text.iter().position(|byte| matches!(byte, b'=' | b'>')) else {
                break;
            };
            let Some(quoted) = text[equals..].strip_prefix(b"=\"") else {
                break;
            };
            let Some(end) = quoted.iter().position(|byte| *byte == b'"') else {
                break;
            };
            attributes.push((&text[..equals], &quoted[..end]));
            text = &quoted[end + 1..];
        }
        Self { attributes }
    }

    fn value(&self, name: &str) -> Option<&'a [u8]> {
        self.attributes
            .iter()
            .find(|(attribute, _)| *attribute == name.as_bytes())
            .map(|(_, value)| *value)
    }

    fn number(&self, name: &str) -> Option<u32> {
        std::str::from_utf8(self.value(name)?).ok()?.parse().ok()
    }
}

/// Every element that starts with `tag`, which includes the space after it.
fn elements<'a>(file: &'a [u8], tag: &'static [u8]) -> impl Iterator<Item = Element<'a>> {
    let mut rest = file;
    std::iter::from_fn(move || {
        let start = rest.windows(tag.len()).position(|window| window == tag)?;
        rest = &rest[start + tag.len()..];
        Some(Element::read(rest))
    })
}

fn decode(value: &[u8]) -> Option<RgbaImage> {
    let encoded = base64::engine::general_purpose::STANDARD
        .decode(without_line_breaks(value))
        .inspect_err(|error| log::warn!("a backglass picture is damaged: {error}"))
        .ok()?;
    image::load_from_memory(&encoded)
        .inspect_err(|error| log::warn!("a backglass picture does not decode: {error}"))
        .ok()
        .map(image::DynamicImage::into_rgba8)
}

/// Some editors wrap the base64, and XML writes a wrapped attribute's line
/// breaks as character references such as `&#xD;`.
fn without_line_breaks(value: &[u8]) -> Vec<u8> {
    let mut in_reference = false;
    value
        .iter()
        .copied()
        .filter(|byte| {
            let skipped = in_reference || *byte == b'&' || byte.is_ascii_whitespace();
            in_reference = (in_reference || *byte == b'&') && *byte != b';';
            !skipped
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_artwork_is_found_among_other_pictures() {
        let file = br#"<B><Bulb Image="AAAA" /><Images>
            <BackglassImage Value="aGVs&#xD;&#xA;bG8=" FileName="a.png" />
            <ThumbnailImage Value="AAAA" /></Images></B>"#;
        let element = elements(file, b"<BackglassImage ").next().unwrap();
        assert_eq!(
            without_line_breaks(element.value("Value").unwrap()),
            b"aGVsbG8="
        );
        assert_eq!(artwork(b"<BackglassImage FileName=\"a\" />"), None);
        assert_eq!(artwork(b"<Images></Images>"), None);
        assert_eq!(
            speaker_panel_height(br#"<GrillHeight Value="475" />"#),
            Some(475)
        );
    }

    #[test]
    fn bulbs_know_what_lights_them() {
        let bulb = |attributes: &str| {
            let file = format!(
                r#"<Bulb Parent="Backglass" {attributes} LocX="5" LocY="6" Width="7" Height="8" Image="AAAA" />"#
            );
            bulbs(file.as_bytes())
                .next()
                .map(|bulb| (bulb.driver, bulb.inverted, bulb.columns, bulb.rows))
        };
        let place = (5..12, 6..14);
        let lit_by = |driver, inverted| Some((driver, inverted, place.0.clone(), place.1.clone()));
        assert_eq!(
            bulb(r#"RomID="29" RomIDType="2" RomInverted="1" Visible="1""#),
            lit_by(LampDriver::Solenoid(29), true)
        );
        assert_eq!(
            bulb(r#"RomID="18" RomIDType="1" InitialState="1""#),
            lit_by(LampDriver::Lamp(18), false)
        );
        assert_eq!(
            bulb(r#"RomID="2" RomIDType="3""#),
            lit_by(LampDriver::IlluminationString(2), false)
        );
        assert_eq!(
            bulb(r#"RomID="0" RomIDType="0" InitialState="1""#),
            lit_by(LampDriver::Always, false)
        );
        // Lit by an animation, hidden, or part of the other variant.
        assert_eq!(bulb(r#"RomID="0" RomIDType="0" InitialState="0""#), None);
        assert_eq!(bulb(r#"RomID="1" RomIDType="1" Visible="0""#), None);
        assert_eq!(bulb(r#"RomID="1" RomIDType="1" DualMode="2""#), None);
    }
}
