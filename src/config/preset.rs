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

/// Aspect ratio behavior stored per camera slot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AspectRatioMode {
    /// Force widescreen 16:9 inside the slot (fixes NVRs signaling 4:3 SAR).
    #[default]
    SixteenByNine,
    /// Preserve the stream's reported native aspect ratio.
    Original,
    /// Stretch/crop to fill the entire slot area.
    Fill,
    /// Force classic 4:3 inside the slot.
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
    /// Aspect ratio mode for this individual camera slot.
    #[serde(default)]
    pub aspect_ratio: AspectRatioMode,
}

impl SlotAssignment {
    pub const fn new(channel: u8, stream: StreamProfile, aspect_ratio: AspectRatioMode) -> Self {
        Self {
            channel,
            stream,
            aspect_ratio,
        }
    }
}

/// User-defined clickable viewing preset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub layout: LayoutKind,
    pub slots: Vec<SlotAssignment>,
    /// Optional custom vertical divider fraction (0.15..=0.85, left column width ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_x: Option<f32>,
    /// Optional custom horizontal divider fraction (0.15..=0.85, top row height ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_y: Option<f32>,
}

impl Preset {
    /// Creates a new preset from a layout template with sensible default channel/stream assignments.
    pub fn from_layout(
        name: String,
        layout: LayoutKind,
        default_aspect: AspectRatioMode,
        max_channels: u8,
    ) -> Self {
        let max_ch = max_channels.max(1);
        let count = layout.slot_count();
        let slots = (0..count)
            .map(|idx| {
                let channel = ((idx as u8) % max_ch) + 1;
                let stream = match layout {
                    LayoutKind::Single | LayoutKind::TwoSideBySide => StreamProfile::Main,
                    LayoutKind::ThreeFeatured if idx == 0 => StreamProfile::Main,
                    _ => StreamProfile::Extra,
                };
                SlotAssignment::new(channel, stream, default_aspect)
            })
            .collect();

        Self {
            name,
            layout,
            slots,
            split_x: None,
            split_y: None,
        }
    }

    /// Ensures `slots` matches `self.layout.slot_count()`, filling new slots with `default_aspect`.
    pub fn ensure_slot_count(&mut self, max_channels: u8, default_aspect: AspectRatioMode) {
        let max_ch = max_channels.max(1);
        let needed = self.layout.slot_count();
        while self.slots.len() < needed {
            let next_ch = ((self.slots.len() as u8) % max_ch) + 1;
            self.slots
                .push(SlotAssignment::new(next_ch, StreamProfile::Extra, default_aspect));
        }
        self.slots.truncate(needed);
    }

    /// Applies an aspect ratio mode to all slots in this preset.
    pub fn apply_aspect_to_all(&mut self, mode: AspectRatioMode) {
        for slot in &mut self.slots {
            slot.aspect_ratio = mode;
        }
    }

    /// Default presets tailored for a 4-channel NVR (with 3 active cameras).
    pub fn defaults() -> Vec<Self> {
        vec![
            Self::from_layout(
                "3 Cameras (1+2)".to_owned(),
                LayoutKind::ThreeFeatured,
                AspectRatioMode::SixteenByNine,
                4,
            ),
            Self::from_layout(
                "All 4 (2x2 Grid)".to_owned(),
                LayoutKind::Quad,
                AspectRatioMode::SixteenByNine,
                4,
            ),
            Self::from_layout(
                "Camera 1 (Full)".to_owned(),
                LayoutKind::Single,
                AspectRatioMode::SixteenByNine,
                4,
            ),
            Self::from_layout(
                "Cameras 1 & 2".to_owned(),
                LayoutKind::TwoSideBySide,
                AspectRatioMode::SixteenByNine,
                4,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_layout_initializes_expected_slots_and_aspect() {
        let preset = Preset::from_layout(
            "Custom 3".to_owned(),
            LayoutKind::ThreeFeatured,
            AspectRatioMode::Fill,
            4,
        );
        assert_eq!(preset.slots.len(), 3);
        assert_eq!(preset.slots[0].stream, StreamProfile::Main);
        assert_eq!(preset.slots[1].stream, StreamProfile::Extra);
        assert!(preset.slots.iter().all(|s| s.aspect_ratio == AspectRatioMode::Fill));
    }

    #[test]
    fn legacy_preset_toml_without_per_slot_aspect_deserializes() {
        let raw = r#"
name = "Legacy"
layout = "two_side_by_side"
aspect_ratio = "sixteen_by_nine"

[[slots]]
channel = 1
stream = "main"

[[slots]]
channel = 2
stream = "extra"
aspect_ratio = "fill"
"#;
        let preset: Preset = toml::from_str(raw).expect("parse legacy preset");
        assert_eq!(preset.slots.len(), 2);
        assert_eq!(preset.slots[0].aspect_ratio, AspectRatioMode::SixteenByNine);
        assert_eq!(preset.slots[1].aspect_ratio, AspectRatioMode::Fill);
    }
}
