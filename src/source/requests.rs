//! Requests that name something other than a file: libraries of `tcolorbox`
//! and fonts called by their family name.
use crate::source::parser::{ParsedCommand, split_names};

/// Libraries that `tcolorbox` loads for its collective option names.
const MANY: [&str; 6] = [
    "raster",
    "skins",
    "breakable",
    "hooks",
    "theorems",
    "fitting",
];
const MOST: [&str; 5] = ["listingsutf8", "external", "magazine", "vignette", "poster"];
const ALL: [&str; 3] = ["minted", "documentation", "xparse"];

/// Font families of TeX Live whose files have unrelated names.
const FONT_FILES: [(&str, &str); 8] = [
    ("latinmodernroman", "lmroman10-regular.otf"),
    ("latinmodernsans", "lmsans10-regular.otf"),
    ("latinmodernmono", "lmmono10-regular.otf"),
    ("linuxlibertineo", "LinLibertine_R.otf"),
    ("linuxbiolinumo", "LinBiolinum_R.otf"),
    ("cmuserif", "cmunrm.otf"),
    ("cmusansserif", "cmunss.otf"),
    ("cmutypewritertext", "cmuntt.otf"),
];

/// Files of the `tcolorbox` libraries that a command loads, either by
/// `\tcbuselibrary` or as options of the package. Other option names lead to
/// files that do not exist, which callers ignore.
pub(crate) fn library_files(command: &ParsedCommand) -> Vec<String> {
    let names = match command.name.as_str() {
        "tcbuselibrary" => command
            .required
            .iter()
            .flat_map(|value| split_names(value))
            .collect(),
        "usepackage" | "RequirePackage"
            if command
                .required
                .iter()
                .any(|value| split_names(value).iter().any(|name| name == "tcolorbox")) =>
        {
            command.options.clone()
        }
        _ => Vec::new(),
    };
    let mut libraries = Vec::new();
    for name in &names {
        let collective: &[&[&str]] = match name.as_str() {
            "many" => &[&MANY],
            "most" => &[&MANY, &MOST],
            "all" => &[&MANY, &MOST, &ALL],
            name if name.bytes().all(|byte| byte.is_ascii_alphanumeric()) => &[&[name]],
            _ => &[],
        };
        for library in collective.iter().copied().flatten() {
            let file = format!("tcb{library}.code.tex");
            if !libraries.contains(&file) {
                libraries.push(file);
            }
        }
    }
    libraries
}

/// Commands of `fontspec`, `babel`, and `xeCJK` that take a font name, with
/// the number of braced arguments up to and including it.
pub(crate) fn font_command_arity(command: &str) -> Option<usize> {
    match command {
        "setmainfont" | "setromanfont" | "setsansfont" | "setmonofont" | "setmathfont"
        | "setmathrm" | "setmathsf" | "setmathtt" | "setboldmathrm" | "fontspec"
        | "newfontfamily" | "newfontface" | "setCJKmainfont" | "setCJKsansfont"
        | "setCJKmonofont" | "newCJKfontfamily" => Some(1),
        "babelfont" | "setCJKfamilyfont" => Some(2),
        _ => None,
    }
}

/// The font that a command names literally. A `Path` option says that the
/// document brings its own files.
pub(crate) fn font_name(command: &ParsedCommand) -> Option<&str> {
    let arity = font_command_arity(&command.name)?;
    let name = command.required.get(arity - 1)?.trim();
    let literal = !name.is_empty()
        && name.len() <= 128
        && !name.contains(['\\', '#', '{', '}', '/', '[', ']', ':', '"', '~'])
        && !name.contains(char::is_control);
    let own_files = command.options.iter().any(|option| {
        option
            .split_once('=')
            .map_or(option.as_str(), |(key, _)| key)
            .trim()
            == "Path"
    });
    (literal && !own_files).then_some(name)
}

/// Compares family names, `PostScript` names, and filenames: `Source Sans 3`
/// and `SourceSans3-Regular.otf` both start with `sourcesans3`.
pub(crate) fn font_key(name: &str) -> String {
    let stem = font_stem(name).unwrap_or(name);
    let key = stem
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    if key.is_empty() {
        // Names in other scripts, which no font file in TeX Live uses.
        name.to_lowercase()
    } else {
        key
    }
}

/// Whether a font file supplies the family or face with this [`font_key`].
pub(crate) fn is_font_file(file: &str, key: &str) -> bool {
    if let Some((_, known)) = FONT_FILES.iter().find(|(family, _)| *family == key) {
        return file == *known;
    }
    font_stem(file).is_some_and(|stem| {
        font_key(stem) == key
            || stem
                .split_once('-')
                .is_some_and(|(family, _)| font_key(family) == key)
    })
}

fn font_stem(file: &str) -> Option<&str> {
    let (stem, extension) = file.rsplit_once('.')?;
    ["otf", "ttf", "otc", "ttc"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
        .then_some(stem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::parser::scan_commands;

    fn commands(text: &str) -> Vec<ParsedCommand> {
        scan_commands(text)
            .into_iter()
            .map(|(_, command)| command)
            .collect()
    }

    #[test]
    fn tcolorbox_libraries_are_files() {
        let files = |text: &str| {
            commands(text)
                .iter()
                .flat_map(library_files)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            files("\\tcbuselibrary{skins, breakable}"),
            ["tcbskins.code.tex", "tcbbreakable.code.tex"]
        );
        assert!(files("\\usepackage[most]{tcolorbox}").contains(&"tcbskins.code.tex".to_string()));
        assert_eq!(files("\\usepackage[most]{other}"), [""; 0]);
        assert_eq!(files("\\usepackage{tcolorbox}"), [""; 0]);
        assert_eq!(files("\\tcbuselibrary{\\mine}"), [""; 0]);
    }

    #[test]
    fn fonts_are_read_from_every_argument_form() {
        for (text, expected) in [
            ("\\setmainfont{Source Sans 3}", Some("Source Sans 3")),
            ("\\setmainfont[Scale=1]{Lato}[Ligatures=TeX]", Some("Lato")),
            ("\\newfontfamily\\body[Scale=1]{Roboto}", Some("Roboto")),
            ("\\newfontfamily{\\body}{Roboto}", Some("Roboto")),
            ("\\newfontface\\body {Roboto}[X=1]", Some("Roboto")),
            ("\\babelfont[greek]{rm}[Scale=1]{Gentium}", Some("Gentium")),
            ("\\setCJKfamilyfont{song}{SimSun}", Some("SimSun")),
            ("\\setmainfont{Mine}[Path=fonts/]", None),
            ("\\setmainfont[Path = fonts/, X=1]{Mine}", None),
            ("\\setmainfont{\\chosen}", None),
            ("\\newfontfamily\\body", None),
            ("\\babelfont{rm}", None),
        ] {
            let commands = commands(text);
            assert_eq!(commands.first().and_then(font_name), expected, "{text}");
        }
    }

    #[test]
    fn font_names_match_the_files_that_supply_them() {
        for (name, file, expected) in [
            ("Source Sans 3", "SourceSans3-Light.otf", true),
            ("Source Sans 3", "SourceSans3.sty", false),
            ("Source Sans", "SourceSans3-Light.otf", false),
            ("DejaVu Sans", "DejaVuSans.ttf", true),
            ("DejaVu Sans", "DejaVuSansMono.ttf", false),
            (
                "texgyrepagella-regular.otf",
                "texgyrepagella-regular.otf",
                true,
            ),
            (
                "texgyrepagella-regular.otf",
                "texgyrepagella-bold.otf",
                false,
            ),
            ("TeX Gyre Pagella", "texgyrepagella-regular.otf", true),
            ("Latin Modern Math", "latinmodern-math.otf", true),
            ("Latin Modern Roman", "lmroman10-regular.otf", true),
        ] {
            assert_eq!(
                is_font_file(file, &font_key(name)),
                expected,
                "{name} {file}"
            );
        }
    }
}
