//! Universal GitHub repository discovery, natural-language query parsing,
//! conversational filter refinement, classification, and relevance ranking.
//!
//! All remote repository metadata is treated as untrusted input.

use crate::audit::DetailedRelease;
use crate::providers::github::GitHubReleaseProvider;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::Duration;

const GITHUB_API: &str = "https://api.github.com";

/// Recognized high-level repository kind for search results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifiedKind {
    OpmPackage,
    Software,
    Application,
    Library,
    Plugin,
    MinecraftAddon,
    Theme,
    Wallpaper,
    Dotfiles,
    Documentation,
    AssetOrResource,
    Unknown,
}

impl ClassifiedKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpmPackage => "OPM Package",
            Self::Software => "Software / CLI",
            Self::Application => "Application",
            Self::Library => "Library / SDK",
            Self::Plugin => "Plugin / Extension",
            Self::MinecraftAddon => "Minecraft Add-on",
            Self::Theme => "Theme",
            Self::Wallpaper => "Wallpaper / Art",
            Self::Dotfiles => "Dotfiles / Config",
            Self::Documentation => "Documentation",
            Self::AssetOrResource => "Assets / Resources",
            Self::Unknown => "Unclassified",
        }
    }

    pub const fn is_installable_software(self) -> bool {
        matches!(
            self,
            Self::OpmPackage | Self::Software | Self::Application | Self::Plugin
        )
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "opm" | "opm-package" | "opm_package" => Some(Self::OpmPackage),
            "software" | "cli" | "tool" => Some(Self::Software),
            "app" | "application" | "gui" | "android-app" => Some(Self::Application),
            "lib" | "library" | "sdk" => Some(Self::Library),
            "plugin" | "extension" | "addon" => Some(Self::Plugin),
            "minecraft" | "minecraft-addon" | "mc-addon" | "datapack" | "mod" => {
                Some(Self::MinecraftAddon)
            }
            "theme" | "colorscheme" | "rice" => Some(Self::Theme),
            "wallpaper" | "wallpapers" => Some(Self::Wallpaper),
            "dotfiles" | "config" => Some(Self::Dotfiles),
            "docs" | "documentation" | "guide" => Some(Self::Documentation),
            "asset" | "assets" | "resource" | "resources" => Some(Self::AssetOrResource),
            _ => None,
        }
    }
}

/// Persistent filter context supporting `opm github search` and `opm github refine`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchFilter {
    pub query: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub platform_hint: Option<String>,
    #[serde(default)]
    pub category: Option<ClassifiedKind>,
    #[serde(default)]
    pub has_releases: bool,
    #[serde(default)]
    pub exclude_archived: bool,
    #[serde(default)]
    pub min_stars: Option<u64>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    10
}

impl SearchFilter {
    /// Parse a natural-language query into structured keywords and contextual hints.
    pub fn from_natural_language(input: &str) -> Self {
        let trimmed = input.trim();
        let lower = trimmed.to_ascii_lowercase();
        let mut filter = Self {
            query: trimmed.to_string(),
            exclude_archived: true,
            limit: default_limit(),
            ..Self::default()
        };

        // Infer language hint
        for (token, lang) in [
            ("rust", "rust"),
            ("python", "python"),
            ("golang", "go"),
            (" go ", "go"),
            ("typescript", "typescript"),
            ("javascript", "javascript"),
            ("kotlin", "kotlin"),
            ("java", "java"),
            ("c++", "cpp"),
            ("cpp", "cpp"),
            ("zig", "zig"),
            ("shell", "shell"),
            ("bash", "shell"),
        ] {
            if lower.contains(token) || lower.starts_with("go ") || lower.ends_with(" go") {
                filter.language = Some(lang.to_string());
                break;
            }
        }

        // Infer platform hint
        if lower.contains("android") || lower.contains("termux") {
            filter.platform_hint = Some("android".to_string());
        } else if lower.contains("linux") || lower.contains("terminal") || lower.contains("tui") {
            filter.platform_hint = Some("linux".to_string());
        }

        // Infer category hint
        if lower.contains("minecraft")
            && (lower.contains("addon")
                || lower.contains("add-on")
                || lower.contains("mod")
                || lower.contains("shader")
                || lower.contains("pack"))
        {
            filter.category = Some(ClassifiedKind::MinecraftAddon);
        } else if lower.contains("wallpaper") {
            filter.category = Some(ClassifiedKind::Wallpaper);
        } else if lower.contains("dotfile") {
            filter.category = Some(ClassifiedKind::Dotfiles);
        } else if lower.contains("theme") || lower.contains("colorscheme") {
            filter.category = Some(ClassifiedKind::Theme);
        } else if lower.contains("plugin") || lower.contains("extension") {
            filter.category = Some(ClassifiedKind::Plugin);
        } else if lower.contains("library") || lower.contains("sdk") || lower.contains("crate") {
            filter.category = Some(ClassifiedKind::Library);
        } else if lower.contains("docs")
            || lower.contains("documentation")
            || lower.contains("awesome")
        {
            filter.category = Some(ClassifiedKind::Documentation);
        }

        filter.keywords = extract_keywords(&lower);
        filter
    }

    /// Apply a conversational refinement while preserving existing filters.
    pub fn refine(&self, refinement: &str) -> Self {
        let mut next = self.clone();
        let trimmed = refinement.trim();
        if trimmed.is_empty() {
            return next;
        }
        let lower = trimmed.to_ascii_lowercase();

        if lower.contains("include archived") {
            next.exclude_archived = false;
        } else if lower.contains("exclude archived")
            || lower.contains("no archived")
            || lower.contains("active only")
        {
            next.exclude_archived = true;
        }

        if lower.contains("with releases")
            || lower.contains("has releases")
            || lower.contains("binaries")
            || lower.contains("prebuilt")
        {
            next.has_releases = true;
        } else if lower.contains("any release") || lower.contains("source ok") {
            next.has_releases = false;
        }

        for word in lower.split_whitespace() {
            if let Some(lang) = word
                .strip_prefix("lang:")
                .or_else(|| word.strip_prefix("language:"))
            {
                if !lang.is_empty() {
                    next.language = Some(lang.to_string());
                }
            } else if let Some(topic) = word.strip_prefix("topic:") {
                if !topic.is_empty() {
                    next.topic = Some(topic.to_string());
                }
            } else if let Some(cat) = word
                .strip_prefix("category:")
                .or_else(|| word.strip_prefix("type:"))
            {
                if let Some(parsed) = ClassifiedKind::from_name(cat) {
                    next.category = Some(parsed);
                }
            } else if let Some(stars) = word
                .strip_prefix("stars>")
                .or_else(|| word.strip_prefix("min-stars:"))
            {
                if let Ok(n) = stars.parse::<u64>() {
                    next.min_stars = Some(n);
                }
            } else if let Some(lim) = word.strip_prefix("limit:") {
                if let Ok(n) = lim.parse::<usize>() {
                    next.limit = n.clamp(1, 30);
                }
            }
        }

        // Handle natural phrases like "in rust", "for android", "only themes"
        let tokens: Vec<&str> = lower.split_whitespace().collect();
        for pair in tokens.windows(2) {
            if pair[0] == "in"
                && matches!(
                    pair[1],
                    "rust"
                        | "python"
                        | "go"
                        | "c"
                        | "cpp"
                        | "c++"
                        | "java"
                        | "kotlin"
                        | "typescript"
                        | "javascript"
                        | "zig"
                        | "shell"
                )
            {
                next.language = Some(if pair[1] == "c++" {
                    "cpp".into()
                } else {
                    pair[1].into()
                });
            } else if pair[0] == "for" && matches!(pair[1], "android" | "termux" | "linux") {
                next.platform_hint = Some(if pair[1] == "termux" {
                    "android".into()
                } else {
                    pair[1].into()
                });
            } else if pair[0] == "limit" {
                if let Ok(n) = pair[1].parse::<usize>() {
                    next.limit = n.clamp(1, 30);
                }
            }
        }

        // Merge non-control keywords
        let extra = extract_keywords(&lower);
        for kw in extra {
            if matches!(
                kw.as_str(),
                "include"
                    | "exclude"
                    | "archived"
                    | "releases"
                    | "release"
                    | "binaries"
                    | "prebuilt"
                    | "only"
                    | "active"
                    | "limit"
                    | "any"
                    | "source"
            ) || kw.contains(':')
                || kw.contains('>')
            {
                continue;
            }
            if !next.keywords.contains(&kw) {
                next.keywords.push(kw);
            }
        }

        next.query = format!("{} | {}", self.query, trimmed);
        next
    }

    /// Build the GitHub `/search/repositories?q=...` query expression.
    pub fn to_github_query(&self) -> String {
        let mut parts: Vec<String> = self.keywords.iter().take(6).cloned().collect();
        if parts.is_empty() && !self.query.trim().is_empty() {
            parts.push(self.query.trim().to_string());
        }
        if let Some(lang) = &self.language {
            parts.push(format!("language:{lang}"));
        }
        if let Some(topic) = &self.topic {
            parts.push(format!("topic:{topic}"));
        }
        if self.exclude_archived {
            parts.push("archived:false".to_string());
        }
        if let Some(min_stars) = self.min_stars {
            parts.push(format!("stars:>={min_stars}"));
        }
        parts.join(" ")
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Cannot create state dir: {e}"))?;
        }
        let content = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, content).map_err(|e| format!("Cannot save search filter: {e}"))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("No previous GitHub search state found ({e}). Run `opm github search \"...\"` first."))?;
        toml::from_str(&content).map_err(|e| format!("Invalid saved search state: {e}"))
    }
}

fn extract_keywords(lower: &str) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "a", "an", "the", "for", "with", "and", "or", "in", "on", "of", "to", "from", "that",
        "this", "is", "are", "me", "find", "search", "show", "get", "best", "good", "want", "need",
        "that", "which", "very", "my",
    ];
    let mut out = Vec::new();
    for raw in lower.split(|c: char| {
        !c.is_alphanumeric() && c != '-' && c != '_' && c != '+' && c != ':' && c != '>'
    }) {
        let w = raw.trim_matches(|c: char| c == '-' || c == '_');
        if w.len() < 2 || STOP_WORDS.contains(&w) {
            continue;
        }
        if !out.contains(&w.to_string()) {
            out.push(w.to_string());
        }
    }
    out
}

/// Raw candidate data gathered from GitHub Search API (and optional README/release inspection).
#[derive(Debug, Clone, Default)]
pub struct SearchCandidate {
    pub full_name: String,
    pub html_url: String,
    pub description: Option<String>,
    pub language: Option<String>,
    pub topics: Vec<String>,
    pub stargazers_count: u64,
    pub archived: bool,
    pub license: Option<String>,
    pub pushed_at: Option<String>,
    pub has_downloads: bool,
    pub readme_excerpt: Option<String>,
    pub latest_release: Option<DetailedRelease>,
}

/// Ranked, explained search result displayed by `opm github search` / `refine`.
#[derive(Debug, Clone)]
pub struct RankedRepository {
    pub full_name: String,
    pub html_url: String,
    pub description: Option<String>,
    pub language: Option<String>,
    pub kind: ClassifiedKind,
    pub installable: bool,
    pub has_compatible_asset: bool,
    pub latest_tag: Option<String>,
    pub compatible_asset: Option<String>,
    pub stars: u64,
    pub score: i32,
    pub reasons: Vec<String>,
    pub risks: Vec<String>,
}

/// Classify a repository from metadata, topics, README text, and release assets.
pub fn classify_candidate(c: &SearchCandidate) -> ClassifiedKind {
    let name_lower = c.full_name.to_ascii_lowercase();
    let desc_lower = c
        .description
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let topics_lower: Vec<String> = c.topics.iter().map(|t| t.to_ascii_lowercase()).collect();
    let readme_lower = c
        .readme_excerpt
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let combined = format!(
        "{name_lower} {desc_lower} {} {readme_lower}",
        topics_lower.join(" ")
    );

    if let Some(rel) = &c.latest_release {
        if rel.assets.iter().any(|a| a.name == "opm.toml") {
            return ClassifiedKind::OpmPackage;
        }
    }

    if topics_lower.iter().any(|t| {
        matches!(
            t.as_str(),
            "minecraft-addon"
                | "mcaddon"
                | "mcpack"
                | "datapack"
                | "minecraft-mod"
                | "bedrock-addon"
        )
    }) || (combined.contains("minecraft")
        && (combined.contains("addon")
            || combined.contains("add-on")
            || combined.contains("mcaddon")
            || combined.contains("mcpack")
            || combined.contains("datapack")
            || combined.contains("shader")))
    {
        return ClassifiedKind::MinecraftAddon;
    }

    if topics_lower
        .iter()
        .any(|t| matches!(t.as_str(), "wallpaper" | "wallpapers"))
        || name_lower.contains("wallpaper")
    {
        return ClassifiedKind::Wallpaper;
    }

    if topics_lower
        .iter()
        .any(|t| matches!(t.as_str(), "dotfiles" | "nix-config" | "hyprland-config"))
        || name_lower.contains("dotfiles")
    {
        return ClassifiedKind::Dotfiles;
    }

    if topics_lower.iter().any(|t| {
        matches!(
            t.as_str(),
            "theme" | "themes" | "colorscheme" | "icon-theme" | "gtk-theme"
        )
    }) || (name_lower.contains("theme") && !combined.contains("library"))
    {
        return ClassifiedKind::Theme;
    }

    if topics_lower.iter().any(|t| {
        matches!(
            t.as_str(),
            "awesome" | "awesome-list" | "documentation" | "tutorial" | "book" | "guide"
        )
    }) || name_lower.contains("awesome-")
        || (c.language.is_none()
            && (combined.contains("curated list") || combined.contains("documentation")))
    {
        return ClassifiedKind::Documentation;
    }

    if topics_lower.iter().any(|t| {
        matches!(
            t.as_str(),
            "plugin" | "extension" | "neovim-plugin" | "vscode-extension"
        )
    }) {
        return ClassifiedKind::Plugin;
    }

    if topics_lower
        .iter()
        .any(|t| matches!(t.as_str(), "library" | "sdk" | "framework" | "crate"))
        || desc_lower.contains("library for")
        || desc_lower.contains("rust crate")
        || desc_lower.contains("python package")
    {
        return ClassifiedKind::Library;
    }

    if let Some(rel) = &c.latest_release {
        if rel.assets.iter().any(|a| {
            let n = a.name.to_ascii_lowercase();
            n.ends_with(".apk") || n.ends_with(".appimage") || n.ends_with(".deb")
        }) {
            return ClassifiedKind::Application;
        }
        if !rel.assets.is_empty() {
            return ClassifiedKind::Software;
        }
    }

    if c.language.is_some() {
        if combined.contains("android")
            || combined.contains("music player")
            || combined.contains("app ")
        {
            return ClassifiedKind::Application;
        }
        return ClassifiedKind::Software;
    }

    if combined.contains("asset") || combined.contains("font") || combined.contains("icon") {
        return ClassifiedKind::AssetOrResource;
    }

    ClassifiedKind::Unknown
}

/// Evaluate and rank candidates by relevance, compatibility, binaries, maintenance, and docs.
pub fn rank_candidates(
    candidates: &[SearchCandidate],
    filter: &SearchFilter,
    target_os: &str,
    target_arch: &str,
) -> Vec<RankedRepository> {
    let mut results = Vec::new();

    for c in candidates {
        if filter.exclude_archived && c.archived {
            continue;
        }
        if let Some(min_stars) = filter.min_stars {
            if c.stargazers_count < min_stars {
                continue;
            }
        }

        let kind = classify_candidate(c);
        if let Some(want_cat) = filter.category {
            if kind != want_cat {
                continue;
            }
        }

        let (has_compat, compat_asset) = find_compatible_release_asset(c, target_os, target_arch);
        if filter.has_releases && c.latest_release.is_none() {
            continue;
        }

        let mut score: i32 = 0;
        let mut reasons = Vec::new();
        let mut risks = Vec::new();

        let text = format!(
            "{} {} {} {}",
            c.full_name.to_ascii_lowercase(),
            c.description
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase(),
            c.topics.join(" ").to_ascii_lowercase(),
            c.readme_excerpt
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase()
        );

        let matched_keywords: Vec<&str> = filter
            .keywords
            .iter()
            .filter(|kw| !kw.contains(':') && !kw.contains('>') && text.contains(kw.as_str()))
            .map(String::as_str)
            .collect();
        if !matched_keywords.is_empty() {
            score += (matched_keywords.len() as i32) * 18;
            reasons.push(format!("Matches keywords: {}", matched_keywords.join(", ")));
        }

        if let Some(want_lang) = &filter.language {
            if c.language
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(want_lang))
            {
                score += 20;
                reasons.push(format!(
                    "Written in {}",
                    c.language.as_deref().unwrap_or(want_lang)
                ));
            }
        }

        if kind == ClassifiedKind::OpmPackage {
            score += 35;
            reasons.push("OPM-native package with verified manifest support".into());
        } else if kind.is_installable_software() {
            score += 12;
            reasons.push(format!("Classified as {}", kind.label()));
        } else {
            score -= 8;
            risks.push(format!(
                "Classified as {} (not an executable package)",
                kind.label()
            ));
        }

        if has_compat {
            score += 28;
            reasons.push(format!(
                "Prebuilt artifact compatible with {target_os}-{target_arch}: {}",
                compat_asset.as_deref().unwrap_or("binary")
            ));
        } else if c.latest_release.is_some() {
            score += 6;
            reasons.push("Has published GitHub release".into());
            if kind.is_installable_software() {
                risks.push(format!(
                    "No prebuilt asset matched {target_os}-{target_arch}; source build may be required"
                ));
            }
        } else if kind.is_installable_software() {
            risks.push("No published GitHub release found".into());
        }

        if let Some(hint) = &filter.platform_hint {
            if text.contains(hint.as_str()) {
                score += 12;
                reasons.push(format!("Mentions {hint} support"));
            }
        }

        if c.archived {
            score -= 30;
            risks.push("Repository is archived (unmaintained)".into());
        } else if let Some(pushed) = &c.pushed_at {
            if pushed.starts_with("2025") || pushed.starts_with("2026") {
                score += 10;
                reasons.push(format!(
                    "Recently active ({})",
                    &pushed[..pushed.len().min(10)]
                ));
            } else {
                risks.push(format!("Last push was {}", &pushed[..pushed.len().min(10)]));
            }
        }

        if c.license.is_some() {
            score += 5;
            reasons.push(format!(
                "License: {}",
                c.license.as_deref().unwrap_or("set")
            ));
        } else {
            risks.push("No recognized license declared".into());
        }

        if c.readme_excerpt.as_ref().is_some_and(|r| r.len() >= 80) {
            score += 6;
            reasons.push("Includes substantial README documentation".into());
        }

        // Mild popularity tie-breaker (capped so popularity never dominates relevance/compatibility)
        score += ((c.stargazers_count as f64).log10().max(0.0) * 3.0).round() as i32;

        results.push(RankedRepository {
            full_name: c.full_name.clone(),
            html_url: c.html_url.clone(),
            description: c.description.clone(),
            language: c.language.clone(),
            kind,
            installable: kind.is_installable_software(),
            has_compatible_asset: has_compat,
            latest_tag: c.latest_release.as_ref().map(|r| r.release.version.clone()),
            compatible_asset: compat_asset,
            stars: c.stargazers_count,
            score,
            reasons,
            risks,
        });
    }

    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.full_name.cmp(&b.full_name))
    });
    results.truncate(filter.limit.max(1));
    results
}

fn find_compatible_release_asset(
    c: &SearchCandidate,
    target_os: &str,
    target_arch: &str,
) -> (bool, Option<String>) {
    let Some(rel) = &c.latest_release else {
        return (false, None);
    };
    let os_tokens: &[&str] = match target_os {
        "android" => &["android", "termux"],
        "linux" => &["linux", "unknown-linux"],
        other => return (false, Some(other.to_string())),
    };
    let arch_tokens: &[&str] = match target_arch {
        "aarch64" => &["aarch64", "arm64"],
        "x86_64" => &["x86_64", "amd64", "x64"],
        _ => &[],
    };

    for asset in &rel.assets {
        let lower = asset.name.to_ascii_lowercase();
        if lower.ends_with(".sha256") || lower.ends_with(".sig") || lower.ends_with(".toml") {
            continue;
        }
        if target_os == "android" && lower.ends_with(".apk") {
            return (true, Some(asset.name.clone()));
        }
        let os_ok = os_tokens.iter().any(|t| lower.contains(t));
        let arch_ok = arch_tokens.iter().any(|t| lower.contains(t));
        if os_ok && arch_ok {
            return (true, Some(asset.name.clone()));
        }
    }
    (false, None)
}

#[derive(Debug, Deserialize)]
struct SearchApiResponse {
    #[serde(default)]
    items: Vec<SearchApiItem>,
}

#[derive(Debug, Deserialize)]
struct SearchApiItem {
    full_name: String,
    html_url: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    stargazers_count: u64,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    license: Option<SearchApiLicense>,
    #[serde(default)]
    pushed_at: Option<String>,
    #[serde(default)]
    has_downloads: bool,
}

#[derive(Debug, Deserialize)]
struct SearchApiLicense {
    #[serde(default)]
    spdx_id: Option<String>,
}

/// Live GitHub Search API client (supports custom `api_base` for mocked tests).
pub struct GitHubSearchClient {
    client: Client,
    provider: GitHubReleaseProvider,
    api_base: String,
}

impl GitHubSearchClient {
    pub fn new() -> Result<Self, String> {
        Self::with_api_base(GITHUB_API)
    }

    pub fn with_api_base(api_base: impl Into<String>) -> Result<Self, String> {
        let base = api_base.into().trim_end_matches('/').to_string();
        let client =
            crate::providers::github::build_github_api_client(&base, Duration::from_secs(20))?;
        Ok(Self {
            client,
            provider: GitHubReleaseProvider::with_api_base(&base)?,
            api_base: base,
        })
    }

    /// Search public GitHub repositories, inspect releases for top candidates, and rank results.
    pub fn search(
        &self,
        filter: &SearchFilter,
        target_os: &str,
        target_arch: &str,
    ) -> Result<Vec<RankedRepository>, String> {
        let q = filter.to_github_query();
        if q.trim().is_empty() {
            return Err("Search query cannot be empty.".into());
        }

        let per_page = (filter.limit * 2).clamp(10, 30);
        let mut url = reqwest::Url::parse(&format!("{}/search/repositories", self.api_base))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("q", &q)
            .append_pair("per_page", &per_page.to_string());

        let mut req = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if crate::providers::github::is_github_api_url(&self.api_base) {
            if let Ok(token) = std::env::var("OPM_GITHUB_TOKEN") {
                if !token.trim().is_empty() {
                    req = req.bearer_auth(token.trim());
                }
            }
        }

        let resp = req
            .send()
            .map_err(|e| format!("GitHub search request failed: {e}"))?;
        let allow_loopback = reqwest::Url::parse(&self.api_base).is_ok_and(|u| {
            u.scheme() == "http"
                && u.host_str()
                    .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        });
        crate::providers::github::validate_github_api_url(resp.url(), allow_loopback)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("GitHub search failed: HTTP {status}"));
        }

        let parsed: SearchApiResponse = resp
            .json()
            .map_err(|e| format!("Invalid GitHub search response: {e}"))?;

        let mut candidates = Vec::with_capacity(parsed.items.len());
        for (idx, item) in parsed.items.into_iter().enumerate() {
            let mut latest_release = None;
            // Enrich top results with release metadata while respecting API rate limits.
            if idx < filter.limit {
                if let Some((owner, repo)) = item.full_name.split_once('/') {
                    latest_release = self
                        .provider
                        .fetch_latest_detailed(owner, repo)
                        .ok()
                        .flatten();
                }
            }
            candidates.push(SearchCandidate {
                full_name: item.full_name,
                html_url: item.html_url,
                description: item.description,
                language: item.language,
                topics: item.topics,
                stargazers_count: item.stargazers_count,
                archived: item.archived,
                license: item
                    .license
                    .and_then(|l| l.spdx_id)
                    .filter(|s| s != "NOASSERTION"),
                pushed_at: item.pushed_at,
                has_downloads: item.has_downloads,
                readme_excerpt: None,
                latest_release,
            });
        }

        Ok(rank_candidates(&candidates, filter, target_os, target_arch))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{UpstreamRelease, UpstreamReleaseAsset};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parses_natural_language_and_refines_filters() {
        let f =
            SearchFilter::from_natural_language("lightweight Rust terminal file manager for Linux");
        assert_eq!(f.language.as_deref(), Some("rust"));
        assert_eq!(f.platform_hint.as_deref(), Some("linux"));
        assert!(f.keywords.contains(&"terminal".to_string()));
        assert!(f.exclude_archived);

        let refined = f.refine("with releases for android limit:5");
        assert_eq!(refined.language.as_deref(), Some("rust"));
        assert_eq!(refined.platform_hint.as_deref(), Some("android"));
        assert!(refined.has_releases);
        assert_eq!(refined.limit, 5);
    }

    #[test]
    fn classifies_minecraft_addons_themes_wallpapers_dotfiles_and_apps() {
        let mk = |name: &str, desc: &str, topics: &[&str], lang: Option<&str>| SearchCandidate {
            full_name: name.into(),
            description: Some(desc.into()),
            topics: topics.iter().map(|s| s.to_string()).collect(),
            language: lang.map(str::to_string),
            ..SearchCandidate::default()
        };

        assert_eq!(
            classify_candidate(&mk(
                "dev/cool-pack",
                "Minecraft Bedrock addon shader",
                &["minecraft-addon"],
                None
            )),
            ClassifiedKind::MinecraftAddon
        );
        assert_eq!(
            classify_candidate(&mk(
                "u/nord-wallpapers",
                "Collection of wallpapers",
                &["wallpaper"],
                None
            )),
            ClassifiedKind::Wallpaper
        );
        assert_eq!(
            classify_candidate(&mk(
                "u/my-dotfiles",
                "Arch dotfiles",
                &["dotfiles"],
                Some("Shell")
            )),
            ClassifiedKind::Dotfiles
        );
        assert_eq!(
            classify_candidate(&mk(
                "u/tokyo-theme",
                "Dark GTK theme",
                &["theme"],
                Some("CSS")
            )),
            ClassifiedKind::Theme
        );
        assert_eq!(
            classify_candidate(&mk(
                "u/awesome-rust",
                "Curated list of Rust tools",
                &["awesome"],
                None
            )),
            ClassifiedKind::Documentation
        );
        assert_eq!(
            classify_candidate(&mk(
                "u/mini-music",
                "Lightweight Android music player",
                &["android"],
                Some("Kotlin")
            )),
            ClassifiedKind::Application
        );
    }

    #[test]
    fn ranks_compatible_maintained_software_ahead_of_popular_wallpaper_repo() {
        let filter = SearchFilter::from_natural_language("Rust terminal file manager");
        let wallpaper = SearchCandidate {
            full_name: "u/rust-terminal-wallpaper".into(),
            html_url: "https://github.com/u/rust-terminal-wallpaper".into(),
            description: Some("Rust terminal wallpaper collection".into()),
            topics: vec!["wallpaper".into()],
            stargazers_count: 50_000,
            ..SearchCandidate::default()
        };
        let tool = SearchCandidate {
            full_name: "u/rtfm".into(),
            html_url: "https://github.com/u/rtfm".into(),
            description: Some("Fast Rust terminal file manager".into()),
            language: Some("Rust".into()),
            license: Some("MIT".into()),
            pushed_at: Some("2026-12-01T00:00:00Z".into()),
            stargazers_count: 150,
            latest_release: Some(DetailedRelease {
                release: UpstreamRelease {
                    version: "v1.2.0".into(),
                    title: None,
                    published_at: None,
                    url: None,
                    release_notes: String::new(),
                },
                assets: vec![UpstreamReleaseAsset {
                    name: "rtfm-1.2.0-linux-aarch64.tar.gz".into(),
                    size: 1024,
                    download_url: "https://github.com/u/rtfm/releases/download/v1.2.0/rtfm.tar.gz"
                        .into(),
                    content_type: None,
                    digest: None,
                }],
            }),
            ..SearchCandidate::default()
        };

        let ranked = rank_candidates(&[wallpaper, tool], &filter, "linux", "aarch64");
        assert_eq!(ranked[0].full_name, "u/rtfm");
        assert!(ranked[0].has_compatible_asset);
        assert!(ranked[0].installable);
        assert!(!ranked[1].installable);
    }

    #[test]
    fn mock_http_search_returns_ranked_results_without_credentials() {
        let search_body = serde_json::json!({
            "items": [{
                "full_name": "Reingl/hello",
                "html_url": "https://github.com/Reingl/hello",
                "description": "Example Rust CLI tool for Android and Linux",
                "language": "Rust",
                "topics": ["cli", "rust"],
                "stargazers_count": 42,
                "archived": false,
                "license": { "spdx_id": "MIT" },
                "pushed_at": "2026-12-20T00:00:00Z",
                "has_downloads": true
            }]
        })
        .to_string();
        let release_body = serde_json::json!({
            "tag_name": "v1.1.0",
            "assets": [
                {
                    "name": "opm.toml",
                    "size": 120,
                    "browser_download_url": "https://github.com/Reingl/hello/releases/download/v1.1.0/opm.toml"
                },
                {
                    "name": "hello-1.1.0-android-aarch64.tar.gz",
                    "size": 4096,
                    "browser_download_url": "https://github.com/Reingl/hello/releases/download/v1.1.0/hello.tar.gz"
                }
            ]
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for body in [search_body, release_body] {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let client = GitHubSearchClient::with_api_base(format!("http://{addr}")).unwrap();
        let filter = SearchFilter::from_natural_language("Rust CLI tool for Android");
        let results = client.search(&filter, "android", "aarch64").unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].full_name, "Reingl/hello");
        assert_eq!(results[0].kind, ClassifiedKind::OpmPackage);
        assert!(results[0].has_compatible_asset);
    }
}
