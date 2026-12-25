//! The Nerd Fonts a host can pick with the `font` setting, and the built-in
//! `nerd-font` tool that installs the pick.
//!
//! Fonts are listed here rather than looked up, because a release archive's
//! name often isn't the family name programs need: `CascadiaCode` installs
//! "CaskaydiaCove Nerd Font", and one archive can hold several families.
//! Templates also need the family before the font is installed, or on a host
//! that never installs it (WSL, where Windows draws the text).

use crate::config::{ToolDef, ToolKind};
use crate::platform::When;

/// Name of the built-in tool, defined whenever a font is set.
pub const TOOL: &str = "nerd-font";

/// Where the installed font directory is linked, relative to the prefix.
pub const LINK: &str = "share/fonts/nerd-font";

/// One font family from a Nerd Fonts release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Font {
    /// What the `font` setting calls it: the archive name, or for an
    /// archive's other families, the family.
    pub name: &'static str,
    /// Release archive it's in, without the extension.
    pub archive: &'static str,
    /// Family name without its "Nerd Font" suffix.
    base: &'static str,
    /// Whether the release has a "Mono" variant (single-width icons).
    has_mono: bool,
    /// Whether the release has a "Propo" variant (proportional icons).
    has_propo: bool,
}

const fn font(
    name: &'static str,
    archive: &'static str,
    base: &'static str,
    has_mono: bool,
    has_propo: bool,
) -> Font {
    Font {
        name,
        archive,
        base,
        has_mono,
        has_propo,
    }
}

impl Font {
    pub fn family(&self) -> String {
        format!("{} Nerd Font", self.base)
    }

    /// The single-width variant's family, or the plain one without it.
    pub fn mono(&self) -> String {
        self.variant(self.has_mono, "Mono")
    }

    /// The proportional variant's family, or the plain one without it.
    pub fn propo(&self) -> String {
        self.variant(self.has_propo, "Propo")
    }

    fn variant(&self, exists: bool, suffix: &str) -> String {
        if exists {
            format!("{} {suffix}", self.family())
        } else {
            self.family()
        }
    }

    /// How this family's file names start, up to the variant and style.
    fn file_prefix(&self) -> String {
        format!("{}NerdFont", self.base.replace(' ', ""))
    }

    /// The tool that installs this font. It's skipped on WSL, where the
    /// terminal takes its fonts from Windows.
    pub fn tool(&self) -> ToolDef {
        ToolDef {
            kind: Some(ToolKind::Github),
            description: Some(format!("{}, from the `font` setting", self.family())),
            category: Some("fonts".into()),
            repo: Some("ryanoasis/nerd-fonts".into()),
            assets: [("any".to_string(), format!("{}.tar.xz", self.archive))].into(),
            font_files: Some(self.file_prefix()),
            // Only a head start: programs rescan changed font directories
            // themselves, so a missing or failing fc-cache is no error.
            post_install: Some(format!(
                "fc-cache -f \"$DFUTIL_PREFIX/{LINK}\" 2>/dev/null || true"
            )),
            when: When {
                os: vec!["linux".into()],
                arch: Vec::new(),
                wsl: Some(false),
            },
            ..ToolDef::default()
        }
    }

    /// Whether the name or family contains `text`, ignoring case and spaces.
    pub fn matches(&self, text: &str) -> bool {
        let text = squash(text);
        squash(self.name).contains(&text) || squash(&self.family()).contains(&text)
    }
}

fn squash(text: &str) -> String {
    text.to_lowercase().replace(' ', "")
}

/// Finds a font by its name or family, ignoring case and spaces.
pub fn find(name: &str) -> Option<&'static Font> {
    let wanted = squash(name);
    FONTS
        .iter()
        .find(|font| squash(font.name) == wanted)
        .or_else(|| {
            FONTS
                .iter()
                .find(|font| squash(font.base) == wanted || squash(&font.family()) == wanted)
        })
}

/// The message for a name [`find`] doesn't know, with similar names.
pub fn unknown(name: &str) -> String {
    let similar: Vec<&str> = FONTS
        .iter()
        .filter(|font| !squash(name).is_empty() && font.matches(name))
        .map(|font| font.name)
        .collect();
    let hint = if similar.is_empty() {
        "https://www.nerdfonts.com/font-downloads shows them all".to_string()
    } else {
        format!("similar: {}", similar.join(", "))
    };
    format!("no Nerd Font named `{name}`; {hint}")
}

/// Every family in the Nerd Fonts v3.5.1 release, in name order: name,
/// archive, family, and whether it has Mono and Propo variants. An archive
/// with several families lists one under the archive name: the family of that
/// name, or the one upstream previews.
#[rustfmt::skip]
pub const FONTS: &[Font] = &[
    font("0xProto", "0xProto", "0xProto", true, true),
    font("3270", "3270", "3270", true, true),
    font("AdwaitaMono", "AdwaitaMono", "AdwaitaMono", true, true),
    font("Agave", "Agave", "Agave", true, true),
    font("AnnotationMono", "AnnotationMono", "AnnotationM", true, true),
    font("AnonymousPro", "AnonymousPro", "AnonymicePro", true, true),
    font("Arimo", "Arimo", "Arimo", false, true),
    font("AtkinsonHyperlegibleMono", "AtkinsonHyperlegibleMono", "AtkynsonMono", true, true),
    font("AurulentSansMono", "AurulentSansMono", "AurulentSansM", true, true),
    font("BigBlueTerm437", "BigBlueTerminal", "BigBlueTerm437", true, true),
    font("BigBlueTerminal", "BigBlueTerminal", "BigBlueTermPlus", true, true),
    font("BitstreamVeraSansMono", "BitstreamVeraSansMono", "BitstromWera", true, true),
    font("CascadiaCode", "CascadiaCode", "CaskaydiaCove", true, true),
    font("CascadiaMono", "CascadiaMono", "CaskaydiaMono", true, true),
    font("CodeNewRoman", "CodeNewRoman", "CodeNewRoman", true, true),
    font("ComicShannsMono", "ComicShannsMono", "ComicShannsMono", true, true),
    font("CommitMono", "CommitMono", "CommitMono", true, true),
    font("Cousine", "Cousine", "Cousine", true, true),
    font("D2Coding", "D2Coding", "D2KodingLigature", true, true),
    font("DaddyTimeMono", "DaddyTimeMono", "DaddyTimeMono", true, true),
    font("DejaVuSansMono", "DejaVuSansMono", "DejaVuSansM", true, true),
    font("DepartureMono", "DepartureMono", "DepartureMono", true, true),
    font("DroidSansMono", "DroidSansMono", "DroidSansM", true, true),
    font("EnvyCodeR", "EnvyCodeR", "EnvyCodeR", true, true),
    font("FantasqueSansMono", "FantasqueSansMono", "FantasqueSansM", true, true),
    font("FiraCode", "FiraCode", "FiraCode", true, true),
    font("FiraMono", "FiraMono", "FiraMono", true, true),
    font("GeistMono", "GeistMono", "GeistMono", true, true),
    font("Go-Mono", "Go-Mono", "GoMono", true, true),
    font("Gohu", "Gohu", "GohuFont 14", true, true),
    font("GohuFont11", "Gohu", "GohuFont 11", true, true),
    font("GohuFontuni11", "Gohu", "GohuFont uni11", true, true),
    font("GohuFontuni14", "Gohu", "GohuFont uni14", true, true),
    font("GoogleSansCode", "GoogleSansCode", "GoogleSansCode", true, true),
    font("Hack", "Hack", "Hack", true, true),
    font("Hasklig", "Hasklig", "Hasklug", true, true),
    font("HeavyData", "HeavyData", "HeavyData", false, true),
    font("Hermit", "Hermit", "Hurmit", true, true),
    font("iA-Writer", "iA-Writer", "iMWritingMono", true, true),
    font("IBMPlexMono", "IBMPlexMono", "BlexMono", true, true),
    font("iMWritingDuo", "iA-Writer", "iMWritingDuo", false, true),
    font("iMWritingQuat", "iA-Writer", "iMWritingQuat", false, true),
    font("Inconsolata", "Inconsolata", "Inconsolata", true, true),
    font("InconsolataGo", "InconsolataGo", "InconsolataGo", true, true),
    font("InconsolataLGC", "InconsolataLGC", "Inconsolata LGC", true, true),
    font("IntelOneMono", "IntelOneMono", "IntoneMono", true, true),
    font("Iosevka", "Iosevka", "Iosevka", true, true),
    font("IosevkaTerm", "IosevkaTerm", "IosevkaTerm", true, true),
    font("IosevkaTermSlab", "IosevkaTermSlab", "IosevkaTermSlab", true, true),
    font("JetBrainsMono", "JetBrainsMono", "JetBrainsMono", true, true),
    font("JetBrainsMonoNL", "JetBrainsMono", "JetBrainsMonoNL", true, true),
    font("Lekton", "Lekton", "Lekton", true, true),
    font("LiberationMono", "LiberationMono", "LiterationMono", true, true),
    font("Lilex", "Lilex", "Lilex", true, true),
    font("LiterationSans", "LiberationMono", "LiterationSans", false, true),
    font("LiterationSerif", "LiberationMono", "LiterationSerif", false, true),
    font("MartianMono", "MartianMono", "MartianMono", true, true),
    font("Meslo", "Meslo", "MesloLGM", true, true),
    font("MesloLGL", "Meslo", "MesloLGL", true, true),
    font("MesloLGLDZ", "Meslo", "MesloLGLDZ", true, true),
    font("MesloLGMDZ", "Meslo", "MesloLGMDZ", true, true),
    font("MesloLGS", "Meslo", "MesloLGS", true, true),
    font("MesloLGSDZ", "Meslo", "MesloLGSDZ", true, true),
    font("Monaspace", "Monaspace", "MonaspiceNe", true, true),
    font("MonaspiceAr", "Monaspace", "MonaspiceAr", true, true),
    font("MonaspiceKr", "Monaspace", "MonaspiceKr", true, true),
    font("MonaspiceRn", "Monaspace", "MonaspiceRn", true, true),
    font("MonaspiceXe", "Monaspace", "MonaspiceXe", true, true),
    font("Monofur", "Monofur", "Monofur", true, true),
    font("Monoid", "Monoid", "Monoid", true, true),
    font("Mononoki", "Mononoki", "Mononoki", true, true),
    font("MPlus", "MPlus", "M+1Code", true, true),
    font("MPlus1", "MPlus", "M+1", false, true),
    font("MPlus2", "MPlus", "M+2", false, true),
    font("MPlusCodeLat50", "MPlus", "M+CodeLat50", true, true),
    font("MPlusCodeLat60", "MPlus", "M+CodeLat60", true, true),
    font("NerdFontsSymbolsOnly", "NerdFontsSymbolsOnly", "Symbols", true, false),
    font("Noto", "Noto", "NotoSansM", true, true),
    font("NotoMono", "Noto", "NotoMono", true, true),
    font("NotoSans", "Noto", "NotoSans", false, true),
    font("NotoSerif", "Noto", "NotoSerif", false, true),
    font("OpenDyslexic", "OpenDyslexic", "OpenDyslexic", false, true),
    font("OpenDyslexicAlt", "OpenDyslexic", "OpenDyslexicAlt", false, true),
    font("OpenDyslexicM", "OpenDyslexic", "OpenDyslexicM", true, true),
    font("Overpass", "Overpass", "Overpass", false, true),
    font("OverpassM", "Overpass", "OverpassM", true, true),
    font("ProFont", "ProFont", "ProFont IIx", true, true),
    font("ProFontWindows", "ProFont", "ProFontWindows", true, true),
    font("ProggyClean", "ProggyClean", "ProggyClean", true, true),
    font("ProggyCleanCE", "ProggyClean", "ProggyClean CE", true, true),
    font("ProggyCleanSZ", "ProggyClean", "ProggyCleanSZ", true, true),
    font("RecMonoCasual", "Recursive", "RecMonoCasual", true, true),
    font("RecMonoDuotone", "Recursive", "RecMonoDuotone", true, true),
    font("RecMonoLinear", "Recursive", "RecMonoLinear", true, true),
    font("Recursive", "Recursive", "RecMonoSmCasual", true, true),
    font("RobotoMono", "RobotoMono", "RobotoMono", true, true),
    font("ShareTechMono", "ShareTechMono", "ShureTechMono", true, true),
    font("SourceCodePro", "SourceCodePro", "SauceCodePro", true, true),
    font("SpaceMono", "SpaceMono", "SpaceMono", true, true),
    font("Terminus", "Terminus", "Terminess", true, true),
    font("Tinos", "Tinos", "Tinos", false, true),
    font("Ubuntu", "Ubuntu", "Ubuntu", false, true),
    font("UbuntuMono", "UbuntuMono", "UbuntuMono", true, true),
    font("UbuntuSans", "UbuntuSans", "UbuntuSans", false, true),
    font("UbuntuSansMono", "UbuntuSans", "UbuntuSansMono", true, true),
    font("VictorMono", "VictorMono", "VictorMono", true, true),
    font("ZedMono", "ZedMono", "ZedMono", true, true),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_come_from_the_table_not_the_archive_name() {
        let cascadia = find("CascadiaCode").unwrap();
        assert_eq!(cascadia.family(), "CaskaydiaCove Nerd Font");
        assert_eq!(cascadia.mono(), "CaskaydiaCove Nerd Font Mono");
        assert_eq!(cascadia.propo(), "CaskaydiaCove Nerd Font Propo");
        // Variants the release doesn't have fall back to the plain family.
        let arimo = find("Arimo").unwrap();
        assert_eq!(arimo.mono(), "Arimo Nerd Font");
        let symbols = find("NerdFontsSymbolsOnly").unwrap();
        assert_eq!(symbols.propo(), "Symbols Nerd Font");
        // Spaces in a family aren't in its file names.
        assert_eq!(find("ProFont").unwrap().file_prefix(), "ProFontIIxNerdFont");
    }

    #[test]
    fn fonts_are_found_by_name_or_family_in_any_case() {
        for text in ["jetbrainsmono", "JetBrainsMono Nerd Font", "JetBrains Mono"] {
            assert_eq!(find(text).unwrap().name, "JetBrainsMono", "{text}");
        }
        assert_eq!(find("MesloLGM").unwrap().name, "Meslo");
        assert_eq!(find("MesloLGS").unwrap().archive, "Meslo");
        assert!(find("").is_none());
        assert!(find("Comic Sans").is_none());
        assert!(unknown("meslo").contains("MesloLGS"));
        assert!(unknown("Comic Sans").contains("nerdfonts.com"));
    }

    #[test]
    fn every_name_finds_its_own_font() {
        for font in FONTS {
            assert_eq!(find(font.name), Some(font));
            assert!(crate::config::is_valid_name(font.name), "{}", font.name);
        }
    }
}
