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
}

/// User-defined clickable viewing preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub layout: LayoutKind,
    pub aspect_ratio: AspectRatioMode,
    pub slots: Vec<SlotAssignment>,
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
                    SlotAssignment {
                        channel: 1,
                        stream: StreamProfile::Main,
                    },
                    SlotAssignment {
                        channel: 2,
                        stream: StreamProfile::Extra,
                    },
                    SlotAssignment {
                        channel: 3,
                        stream: StreamProfile::Extra,
                    },
                ],
            },
            Self {
                name: "All 4 (2x2 Grid)".to_owned(),
                layout: LayoutKind::Quad,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![
                    SlotAssignment {
                        channel: 1,
                        stream: StreamProfile::Extra,
                    },
                    SlotAssignment {
                        channel: 2,
                        stream: StreamProfile::Extra,
                    },
                    SlotAssignment {
                        channel: 3,
                        stream: StreamProfile::Extra,
                    },
                    SlotAssignment {
                        channel: 4,
                        stream: StreamProfile::Extra,
                    },
                ],
            },
            Self {
                name: "Camera 1 (Full 16:9)".to_owned(),
                layout: LayoutKind::Single,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![SlotAssignment {
                    channel: 1,
                    stream: StreamProfile::Main,
                }],
            },
            Self {
                name: "Cameras 1 & 2".to_owned(),
                layout: LayoutKind::TwoSideBySide,
                aspect_ratio: AspectRatioMode::SixteenByNine,
                slots: vec![
                    SlotAssignment {
                        channel: 1,
                        stream: StreamProfile::Main,
                    },
                    SlotAssignment {
                        channel: 2,
                        stream: StreamProfile::Main,
                    },
                ],
            },
        ]
    }
}
