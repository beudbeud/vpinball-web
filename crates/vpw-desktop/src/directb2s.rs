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

/// The `DualMode` of what belongs to the "fantasy" variant of a glass, which
/// replaces the authentic one.
const FANTASY_ONLY: u32 = 2;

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
/// this player does not do. Only what an opening animation leaves lit is lit,
/// from the start.
pub fn bulbs(file: &[u8]) -> impl Iterator<Item = Bulb<'_>> {
    let left_lit = left_lit_by_opening_animations(file);
    elements(file, b"<Bulb ").filter_map(move |element| bulb(&element, &left_lit))
}

/// Many a glass flickers when it is switched on and then stays lit, and has no
/// other light. These are the names of the bulbs that do.
fn left_lit_by_opening_animations(file: &[u8]) -> Vec<&[u8]> {
    /// The value of `LightsStateAtAnimationEnd` that leaves its bulbs on.
    const INVOLVED_LIGHTS_ON: u32 = 2;
    let mut names = Vec::new();
    for (animation, steps) in animations(file) {
        let is = |name, value| animation.number(name) == Some(value);
        let ends = animation.number("Loops").is_some_and(|loops| loops > 0);
        if ends
            && is("StartAnimationAtBackglassStartup", 1)
            && is("LightsStateAtAnimationEnd", INVOLVED_LIGHTS_ON)
            && !is("ResetLightsAtAnimationEnd", 1)
            && !is("DualMode", FANTASY_ONLY)
        {
            let lists = elements(steps, b"<AnimationStep ")
                .flat_map(|step| [step.value("On"), step.value("Off")])
                .flatten();
            names.extend(lists.flat_map(|list| list.split(|byte| *byte == b',')));
        }
    }
    names.retain(|name| !name.is_empty());
    names
}

/// Each animation with the text its steps are in.
fn animations(file: &[u8]) -> impl Iterator<Item = (Element<'_>, &[u8])> {
    const TAG: &[u8] = b"<Animation ";
    const END: &[u8] = b"</Animation>";
    let find = |text: &[u8], tag: &[u8]| text.windows(tag.len()).position(|w| w == tag);
    let mut rest = file;
    std::iter::from_fn(move || {
        rest = &rest[find(rest, TAG)? + TAG.len()..];
        let steps = &rest[..find(rest, END).unwrap_or(rest.len())];
        Some((Element::read(rest), steps))
    })
}

fn bulb<'a>(element: &Element<'a>, left_lit: &[&[u8]]) -> Option<Bulb<'a>> {
    let on_glass = element.value("Parent") == Some(b"Backglass");
    if !on_glass
        || element.number("Visible") == Some(0)
        || element.number("DualMode") == Some(FANTASY_ONLY)
    {
        return None;
    }
    let initially_lit = element.number("InitialState") == Some(1)
        || element
            .value("Name")
            .is_some_and(|name| left_lit.contains(&name));
    let number = element
        .number("RomID")
        .and_then(|id| u8::try_from(id).ok())
        .filter(|id| *id > 0);
    let driver = match (element.number("RomIDType").unwrap_or(0), number) {
        (1, Some(number)) => LampDriver::Lamp(number),
        (2, Some(number)) => LampDriver::Solenoid(number),
        (3, Some(number)) => LampDriver::IlluminationString(number),
        (0, _) | (_, None) if initially_lit => LampDriver::Always,
        _ => return None,
    };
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

    #[test]
    fn an_opening_animation_leaves_its_bulbs_lit() {
        let lit = |animation: &str| {
            let file = format!(
                r#"<Animations><Animation {animation}>
                <AnimationStep Step="1" On="" Off="flash,glass" />
                <AnimationStep Step="2" On="glass" Off="glass" />
                </Animation></Animations>
                <Bulb Parent="Backglass" Name="glass" RomID="0" InitialState="0" LocX="5" LocY="6" Width="7" Height="8" Image="AAAA" />
                <Bulb Parent="Backglass" Name="other" RomID="0" InitialState="0" LocX="5" LocY="6" Width="7" Height="8" Image="AAAA" />"#
            );
            bulbs(file.as_bytes())
                .map(|bulb| (bulb.driver, bulb.initially_lit))
                .collect::<Vec<_>>()
        };
        let opening = r#"StartAnimationAtBackglassStartup="1""#;
        let stays_lit = r#"LightsStateAtAnimationEnd="2""#;
        assert_eq!(
            lit(&format!(r#"Loops="3" {opening} {stays_lit}"#)),
            [(LampDriver::Always, true)]
        );
        // One that never ends, one that ends dark and one nothing starts.
        assert_eq!(lit(&format!(r#"Loops="0" {opening} {stays_lit}"#)), []);
        let ends_dark = r#"LightsStateAtAnimationEnd="1""#;
        assert_eq!(lit(&format!(r#"Loops="3" {opening} {ends_dark}"#)), []);
        assert_eq!(lit(&format!(r#"Loops="3" {stays_lit}"#)), []);
    }
}
