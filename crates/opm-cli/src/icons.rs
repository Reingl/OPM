//! Centralized OPM icon vocabulary with Unicode and strict ASCII fallbacks.
//!
//! Design rules:
//! - Zero emojis or Nerd-Font-only codepoints (works reliably in Termux and plain SSH).
//! - Every icon has a consistent semantic meaning and a text label.
//! - Status icons are distinct from decorative icons.
//! - Icons supplement text; they never replace essential descriptions.

/// Canonical semantic icons used across OPM's CLI, startup sequence, panels, and TUI.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    // Branding & chrome (decorative)
    Brand,
    BrandSmall,
    Nav,
    NavRight,
    Arrow,
    Bullet,
    Dot,
    Section,

    // Domain objects
    Package,
    SystemPackage,
    Repository,
    Download,
    Dependency,
    Settings,
    Audio,
    AudioMuted,
    Terminal,

    // Operations
    Install,
    Remove,
    Update,
    Search,
    Verify,

    // Status indicators (never purely decorative)
    Success,
    Error,
    Warning,
    Security,
    Recovery,
    Info,
    Progress,
    Blocked,
}

impl Icon {
    /// Unicode glyph for UTF-8 capable terminals (standard BMP symbols only).
    pub const fn unicode(self) -> &'static str {
        match self {
            Self::Brand => "◈",
            Self::BrandSmall => "◇",
            Self::Nav => "▸",
            Self::NavRight => "›",
            Self::Arrow => "──»",
            Self::Bullet => "·",
            Self::Dot => "•",
            Self::Section => "▪",

            Self::Package => "▣",
            Self::SystemPackage => "▤",
            Self::Repository => "◎",
            Self::Download => "↓",
            Self::Dependency => "├",
            Self::Settings => "⚙",
            Self::Audio => "♪",
            Self::AudioMuted => "×",
            Self::Terminal => "›",

            Self::Install => "↓",
            Self::Remove => "−",
            Self::Update => "↻",
            Self::Search => "⌕",
            Self::Verify => "✓",

            Self::Success => "✔",
            Self::Error => "✖",
            Self::Warning => "▲",
            Self::Security => "◆",
            Self::Recovery => "↺",
            Self::Info => "ℹ",
            Self::Progress => "◌",
            Self::Blocked => "■",
        }
    }

    /// Safe ASCII fallback for plain/narrow/non-UTF-8 terminals and `TERM=dumb`.
    pub const fn ascii(self) -> &'static str {
        match self {
            Self::Brand => "*",
            Self::BrandSmall => "+",
            Self::Nav => ">",
            Self::NavRight => ">",
            Self::Arrow => "->",
            Self::Bullet => "-",
            Self::Dot => "*",
            Self::Section => "#",

            Self::Package => "[P]",
            Self::SystemPackage => "[S]",
            Self::Repository => "[R]",
            Self::Download => "v",
            Self::Dependency => "|-",
            Self::Settings => "[*]",
            Self::Audio => "[A]",
            Self::AudioMuted => "[x]",
            Self::Terminal => ">",

            Self::Install => "+",
            Self::Remove => "-",
            Self::Update => "~",
            Self::Search => "?",
            Self::Verify => "v",

            Self::Success => "[OK]",
            Self::Error => "[X]",
            Self::Warning => "[!]",
            Self::Security => "[!]",
            Self::Recovery => "[~]",
            Self::Info => "[i]",
            Self::Progress => ".",
            Self::Blocked => "[#]",
        }
    }

    /// Select Unicode or ASCII glyph according to detected terminal capabilities.
    pub const fn glyph(self, unicode: bool) -> &'static str {
        if unicode {
            self.unicode()
        } else {
            self.ascii()
        }
    }

    /// Compact ASCII fallback suitable for narrow (<48 col) columns or tight menus.
    pub const fn compact(self, unicode: bool) -> &'static str {
        if unicode {
            self.unicode()
        } else {
            match self {
                Self::Package => "P",
                Self::SystemPackage => "S",
                Self::Repository => "R",
                Self::Settings => "*",
                Self::Audio => "A",
                Self::AudioMuted => "x",
                Self::Success => "+",
                Self::Error => "X",
                Self::Warning | Self::Security => "!",
                Self::Recovery => "~",
                Self::Info => "i",
                Self::Blocked => "#",
                other => other.ascii(),
            }
        }
    }

    /// Returns `true` when this icon communicates operational or security status.
    #[allow(dead_code)]
    pub const fn is_status(self) -> bool {
        matches!(
            self,
            Self::Success
                | Self::Error
                | Self::Warning
                | Self::Security
                | Self::Recovery
                | Self::Info
                | Self::Progress
                | Self::Blocked
        )
    }

    /// Short plain-text label describing the icon's meaning.
    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Brand | Self::BrandSmall => "OPM",
            Self::Nav | Self::NavRight | Self::Arrow | Self::Terminal => "Navigation",
            Self::Bullet | Self::Dot | Self::Section => "Separator",
            Self::Package => "Package",
            Self::SystemPackage => "System package",
            Self::Repository => "Repository",
            Self::Download => "Download",
            Self::Dependency => "Dependency",
            Self::Settings => "Settings",
            Self::Audio => "Audio on",
            Self::AudioMuted => "Audio muted",
            Self::Install => "Install",
            Self::Remove => "Remove",
            Self::Update => "Update",
            Self::Search => "Search",
            Self::Verify => "Verify",
            Self::Success => "Success",
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Security => "Security",
            Self::Recovery => "Recovery",
            Self::Info => "Information",
            Self::Progress => "In progress",
            Self::Blocked => "Blocked",
        }
    }

    /// Every icon variant in the vocabulary (used by tests and diagnostics).
    #[cfg(test)]
    pub const ALL: &'static [Icon] = &[
        Self::Brand,
        Self::BrandSmall,
        Self::Nav,
        Self::NavRight,
        Self::Arrow,
        Self::Bullet,
        Self::Dot,
        Self::Section,
        Self::Package,
        Self::SystemPackage,
        Self::Repository,
        Self::Download,
        Self::Dependency,
        Self::Settings,
        Self::Audio,
        Self::AudioMuted,
        Self::Terminal,
        Self::Install,
        Self::Remove,
        Self::Update,
        Self::Search,
        Self::Verify,
        Self::Success,
        Self::Error,
        Self::Warning,
        Self::Security,
        Self::Recovery,
        Self::Info,
        Self::Progress,
        Self::Blocked,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_have_non_empty_ascii_and_unicode_without_emojis() {
        for &icon in Icon::ALL {
            assert!(!icon.unicode().is_empty(), "{icon:?} missing unicode");
            assert!(!icon.ascii().is_empty(), "{icon:?} missing ascii");
            assert!(icon.ascii().is_ascii(), "{icon:?} ascii is not pure ASCII");
            assert!(!icon.label().is_empty(), "{icon:?} missing label");
            assert!(!icon.compact(false).is_empty());
            assert!(icon.compact(false).is_ascii());
            assert!(
                icon.unicode().chars().all(|c| (c as u32) < 0x1F000),
                "{icon:?} contains emoji codepoint"
            );
            // Avoid Private Use Area / Nerd Font only glyphs.
            assert!(
                icon.unicode()
                    .chars()
                    .all(|c| !matches!(c as u32, 0xE000..=0xF8FF)),
                "{icon:?} contains private-use Nerd Font glyph"
            );
        }
    }

    #[test]
    fn distinguishes_status_icons_from_decorative_icons() {
        assert!(Icon::Success.is_status());
        assert!(Icon::Error.is_status());
        assert!(Icon::Warning.is_status());
        assert!(Icon::Security.is_status());
        assert!(Icon::Recovery.is_status());
        assert!(Icon::Info.is_status());
        assert!(Icon::Progress.is_status());
        assert!(Icon::Blocked.is_status());

        assert!(!Icon::Brand.is_status());
        assert!(!Icon::Nav.is_status());
        assert!(!Icon::Bullet.is_status());
        assert!(!Icon::Section.is_status());
    }
}
