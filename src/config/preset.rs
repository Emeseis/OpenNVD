use serde::{Deserialize, Serialize};

/// Supported camera grid layouts for 1 to 4 channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutKind {
    /// Single camera filling the viewport.
    Single,
    /// Two cameras side by side (1x2).
    TwoSideBySide,
    /// Three cameras in a 1+2 featured layout (one primary camera + two secondary cameras).
    ThreeFeatured,
    /// Four cameras in a 2x2 grid.
    Quad,
}

impl LayoutKind {
    pub const ALL: [LayoutKind; 4] = [
        LayoutKind::Single,
        LayoutKind::TwoSideBySide,
        LayoutKind::ThreeFeatured,
        LayoutKind::Quad,
    ];

    /// Number of visible camera slots for this layout.
    pub const fn slot_count(self) -> usize {
        match self {
            LayoutKind::Single => 1,
            LayoutKind::TwoSideBySide => 2,
            LayoutKind::ThreeFeatured => 3,
            LayoutKind::Quad => 4,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            LayoutKind::Single => "1 (Fullscreen)",
            LayoutKind::TwoSideBySide => "2 (Side by Side)",
            LayoutKind::ThreeFeatured => "3 (1+2 Featured)",
            LayoutKind::Quad => "4 (2x2 Grid)",
        }
    }
}

/// Stream quality profile exposed by Intelbras/Dahua NVRs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamProfile {
    /// High-resolution main stream (`subtype=0`).
    Main,
    /// Low-bandwidth sub/extra stream (`subtype=1`).
    Extra,
}

impl StreamProfile {
    /// Intelbras/Dahua RTSP `subtype` query parameter value.
    pub const fn subtype_id(self) -> u8 {
        match self {
            StreamProfile::Main => 0,
            StreamProfile::Extra => 1,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            StreamProfile::Main => "Main",
            StreamProfile::Extra => "Extra",
        }
    }
}

/// Aspect ratio behavior saved per preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AspectRatioMode {
    /// Force widescreen 16:9 inside each slot (fixes NVRs signaling 4:3 SAR).
    SixteenByNine,
    /// Preserve the stream's reported native aspect ratio.
    Original,
    /// Stretch/crop to fill the entire slot area.
    Fill,
    /// Force classic 4:3 inside each slot.
    FourByThree,
}

impl AspectRatioMode {
    pub const ALL: [AspectRatioMode; 4] = [
        AspectRatioMode::SixteenByNine,
        AspectRatioMode::Original,
        AspectRatioMode::Fill,
        AspectRatioMode::FourByThree,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            AspectRatioMode::SixteenByNine => "16:9",
            AspectRatioMode::Original => "Original",
            AspectRatioMode::Fill => "Fill",
            AspectRatioMode::FourByThree => "4:3",
        }
    }

    /// Fixed aspect ratio (width / height) when overridden, or `None` for Original/Fill.
    pub const fn fixed_ratio(self) -> Option<f32> {
        match self {
            AspectRatioMode::SixteenByNine => Some(16.0 / 9.0),
            AspectRatioMode::FourByThree => Some(4.0 / 3.0),
            AspectRatioMode::Original | AspectRatioMode::Fill => None,
        }
    }
}

/// Binding between a layout slot and an NVR camera channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotAssignment {
    /// 1-based NVR channel index (1..=4 on NVD 1404 P).
    pub channel: u8,
    /// Stream profile to open for this slot.
    pub stream: StreamProfile,
    /// Optional per-slot aspect ratio override. `None` inherits the preset's aspect ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<AspectRatioMode>,
}

impl SlotAssignment {
    pub const fn new(channel: u8, stream: StreamProfile) -> Self {
        Self {
            channel,
            stream,
            aspect_ratio: None,
        }
    }

    /// Returns this slot's effective aspect ratio, falling back to `preset_default`.
    pub const fn effective_aspect_ratio(&self, preset_default: AspectRatioMode) -> AspectRatioMode {
        match self.aspect_ratio {
            Some(override_mode) => override_mode,
            None => preset_default,
        }
    }
}

/// User-defined clickable viewing preset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub layout: LayoutKind,
    pub aspect_ratio: AspectRatioMode,
    pub slots: Vec<SlotAssignment>,
    /// Optional custom vertical divider fraction (0.15..=0.85, left column width ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_x: Option<f32>,
    /// Optional custom horizontal divider fraction (0.15..=0.85, top row height ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_y: Option<f32>,
}

impl Preset {
    /// Default presets tailored for a 4-channel NVR (with 3 active cameras).
    pub fn defaults() -> Vec<Self> {
        vec![
            Self {
                name: "3 Cameras (1+2)".to_owned(),
                layout: LayoutKind::ThreeFeatured,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![
                    SlotAssignment::new(1, StreamProfile::Main),
                    SlotAssignment::new(2, StreamProfile::Extra),
                    SlotAssignment::new(3, StreamProfile::Extra),
                ],
                split_x: None,
                split_y: None,
            },
            Self {
                name: "All 4 (2x2 Grid)".to_owned(),
                layout: LayoutKind::Quad,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![
                    SlotAssignment::new(1, StreamProfile::Extra),
                    SlotAssignment::new(2, StreamProfile::Extra),
                    SlotAssignment::new(3, StreamProfile::Extra),
                    SlotAssignment::new(4, StreamProfile::Extra),
                ],
                split_x: None,
                split_y: None,
            },
            Self {
                name: "Camera 1 (Full 16:9)".to_owned(),
                layout: LayoutKind::Single,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![SlotAssignment::new(1, StreamProfile::Main)],
                split_x: None,
                split_y: None,
            },
            Self {
                name: "Cameras 1 & 2".to_owned(),
                layout: LayoutKind::TwoSideBySide,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![
                    SlotAssignment::new(1, StreamProfile::Main),
                    SlotAssignment::new(2, StreamProfile::Main),
                ],
                split_x: None,
                split_y: None,
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_aspect_ratio_inherits_or_overrides_preset() {
        let mut slot = SlotAssignment::new(1, StreamProfile::Main);
        assert_eq!(
            slot.effective_aspect_ratio(AspectRatioMode::SixteenByNine),
            AspectRatioMode::SixteenByNine
        );

        slot.aspect_ratio = Some(AspectRatioMode::Fill);
        assert_eq!(
            slot.effective_aspect_ratio(AspectRatioMode::SixteenByNine),
            AspectRatioMode::Fill
        );
    }

    #[test]
    fn legacy_slot_toml_without_aspect_ratio_deserializes() {
        let raw = "channel = 2\nstream = \"extra\"\n";
        let slot: SlotAssignment = toml::from_str(raw).expect("parse legacy slot");
        assert_eq!(slot.channel, 2);
        assert_eq!(slot.stream, StreamProfile::Extra);
        assert_eq!(slot.aspect_ratio, None);
    }
}
