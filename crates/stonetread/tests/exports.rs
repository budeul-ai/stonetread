//! Every type a public signature of the facade names is exported by the facade (an application implements the extension traits and tests its tools with `stonetread` alone).
//!
//! The check reads the facade's own documentation, as an application's developer reads it:
//! `cargo doc -p stonetread --no-deps --all-features` links every type the facade exports and
//! leaves a type it does not export as plain text. A plain-text name of a type the workspace's
//! crates define, in a signature (a method, a field, a variant, an impl), fails the test, with
//! the pages it is on. Generic parameters, associated types and `Self` are not types to export.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The pages of AG-UI's types the facade re-exports from ag-ui-rust as they are.
const AG_UI_PAGES: [&str; 6] = [
    "agui/enum.EventType.html",
    "agui/enum.EventKind.html",
    "a2ui/enum.A2uiVersion.html",
    "agui/enum.Event.html",
    "agui/enum.Message.html",
    "agui/struct.RunAgentInput.html",
];

/// Documents the facade into a directory of its own (kept between runs, so only the first run
/// is slow) and returns the facade's documentation root.
fn document() -> PathBuf {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("exports-doc");
    let output = Command::new(env!("CARGO"))
        .args([
            "doc",
            "-p",
            "stonetread",
            "--no-deps",
            "--all-features",
            "--offline",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("RUSTDOCFLAGS")
        .output()
        .expect("cargo doc could not be started");
    assert!(
        output.status.success(),
        "cargo doc failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    target.join("doc").join("stonetread")
}

fn pages(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the documentation can be read") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            pages(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "html") {
            found.push(path);
        }
    }
}

/// The signatures of a page, as HTML: code headers (methods, impls, variants) and field
/// declarations. The item's own declaration block is left out: it names the item itself. A
/// variant's header starts with the variant's name, which is not a type: it is cut off.
fn signatures(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (open, close) in [
        ("class=\"code-header\">", "</h"),
        ("class=\"structfield section-header\">", "</span>"),
    ] {
        let mut rest = html;
        while let Some(at) = rest.find(open) {
            let before = &rest[rest.floor_char_boundary(at.saturating_sub(120))..at];
            let after = &rest[at + open.len()..];
            let end = after.find(close).unwrap_or(after.len());
            let mut signature = after[..end].to_owned();
            if before.contains("class=\"variant\"") {
                let name_end = signature
                    .find(|c: char| !is_ident(c))
                    .unwrap_or(signature.len());
                signature.replace_range(..name_end, "");
            }
            found.push(signature);
            rest = &after[end..];
        }
    }
    found
}

/// The type names the workspace's crates define (`pub struct`, `enum`, `trait`, `type`): a
/// plain-text name is reported only when it is one of them, so types of other crates (axum,
/// futures) that rustdoc does not link are not counted.
fn workspace_types() -> BTreeSet<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(&crates).expect("the crates can be listed") {
        let src = entry.expect("a crate").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut sources);
        }
    }
    let mut names = BTreeSet::new();
    for file in sources {
        let text = std::fs::read_to_string(&file).expect("a source file can be read");
        for line in text.lines() {
            let line = line.trim_start();
            for keyword in ["pub struct ", "pub enum ", "pub trait ", "pub type "] {
                if let Some(rest) = line.strip_prefix(keyword) {
                    let name: String = rest.chars().take_while(|&c| is_ident(c)).collect();
                    if !name.is_empty() {
                        names.insert(name);
                    }
                }
            }
        }
    }
    names
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a source directory can be read") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The signature as text: a link to a type becomes `@` (exported), a link to anything else
/// (a method's own name, an anchor) becomes its text, other tags become a space, entities are
/// decoded.
fn text_of(signature: &str) -> String {
    const TYPE_LINKS: [&str; 9] = [
        "class=\"struct\"",
        "class=\"enum\"",
        "class=\"trait\"",
        "class=\"type\"",
        "class=\"primitive\"",
        "class=\"union\"",
        "class=\"mod\"",
        "class=\"traitalias\"",
        "class=\"foreigntype\"",
    ];
    let mut out = String::new();
    let mut rest = signature;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tag_end = rest[at..].find('>').map_or(rest.len(), |end| at + end + 1);
        let tag = &rest[at..tag_end];
        if tag.starts_with("<a ") {
            let close = rest[tag_end..]
                .find("</a>")
                .map_or(rest.len(), |end| tag_end + end);
            if TYPE_LINKS.iter().any(|class| tag.contains(class)) {
                out.push('@');
            } else {
                out.push_str(&rest[tag_end..close]);
            }
            rest = &rest[(close + 4).min(rest.len())..];
        } else {
            // A tag ends a word (`Self<div class="where">where` is `Self where`).
            out.push(' ');
            rest = &rest[tag_end..];
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The generic parameters a signature declares: the identifiers that open each top-level
/// segment of a `<..>` right after `fn name`, `impl`, `struct Name`, `enum Name`, `trait Name`
/// or `type Name`.
fn declared_generics(text: &str) -> BTreeSet<String> {
    let mut declared = BTreeSet::new();
    let bytes: Vec<char> = text.chars().collect();
    for (index, &c) in bytes.iter().enumerate() {
        if c != '<' {
            continue;
        }
        // What precedes the `<`: `impl`, or a keyword and a name.
        let before: String = bytes[..index].iter().collect();
        let before = before.trim_end();
        let word_start = before.rfind(|c: char| !is_ident(c)).map_or(0, |at| at + 1);
        let word = &before[word_start..];
        let keyword = before[..word_start]
            .trim_end()
            .rsplit(|c: char| !is_ident(c))
            .next()
            .unwrap_or_default();
        let opens_generics =
            word == "impl" || ["fn", "struct", "enum", "trait", "type", "union"].contains(&keyword);
        if !opens_generics {
            continue;
        }
        let mut depth = 0;
        let mut segment = String::new();
        for &c in &bytes[index..] {
            match c {
                '<' => {
                    depth += 1;
                    if depth == 1 {
                        continue;
                    }
                }
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        declared.insert(first_ident(&segment));
                        break;
                    }
                }
                ',' if depth == 1 => {
                    declared.insert(first_ident(&segment));
                    segment.clear();
                    continue;
                }
                _ => {}
            }
            if depth >= 1 {
                segment.push(c);
            }
        }
    }
    declared
}

fn first_ident(segment: &str) -> String {
    let segment = segment.trim().trim_start_matches("const ");
    segment.chars().take_while(|&c| is_ident(c)).collect()
}

/// Plain-text type names: capitalized identifiers that are not generic parameters, `Self`, an
/// associated type (`::Output`) or an associated type binding (`Item = ..`).
fn unexported(text: &str) -> BTreeSet<String> {
    let generics = declared_generics(text);
    let chars: Vec<char> = text.chars().collect();
    let mut names = BTreeSet::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        let starts = c.is_ascii_uppercase() && (index == 0 || !is_ident(chars[index - 1]));
        if !starts {
            index += 1;
            continue;
        }
        let end = (index..chars.len())
            .find(|&at| !is_ident(chars[at]))
            .unwrap_or(chars.len());
        let name: String = chars[index..end].iter().collect();
        let after: String = chars[end..].iter().take(3).collect();
        let projected = index >= 2 && chars[index - 1] == ':' && chars[index - 2] == ':';
        let binding = after.trim_start().starts_with('=') && !after.trim_start().starts_with("=>");
        let lifetime_or_generic = generics.contains(&name) || name == "Self";
        if !projected && !binding && !lifetime_or_generic {
            names.insert(name);
        }
        index = end;
    }
    names
}

#[test]
fn every_type_a_public_signature_names_is_exported() {
    let root = document();
    let mut files = Vec::new();
    pages(&root, &mut files);
    assert!(
        files.len() > 50,
        "the documentation has too few pages: {}",
        files.len()
    );
    let ours = workspace_types();
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in &files {
        let page = file.strip_prefix(&root).unwrap_or(file);
        // AG-UI's own types, re-exported as they are: their signatures name ag-ui's types,
        // some of which share a name with ours (`Role`, `Tool`, `Interrupt`).
        if AG_UI_PAGES.iter().any(|ag_ui| page == Path::new(ag_ui)) {
            continue;
        }
        let trait_page = page
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("trait."));
        let html = std::fs::read_to_string(file).expect("a page can be read");
        for signature in signatures(&html) {
            // A trait's implementors (`impl Store for Waking`) are not its signature.
            if trait_page && text_of(&signature).trim_start().starts_with("impl") {
                continue;
            }
            for name in unexported(&text_of(&signature))
                .intersection(&ours)
                .cloned()
            {
                let page = file
                    .strip_prefix(&root)
                    .unwrap_or(file)
                    .display()
                    .to_string();
                missing.entry(name).or_default().insert(page);
            }
        }
    }
    let report: Vec<String> = missing
        .iter()
        .map(|(name, pages)| {
            let pages: Vec<&str> = pages.iter().map(String::as_str).take(4).collect();
            format!("{name}: {}", pages.join(", "))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "public signatures name {} types the facade does not export:\n{}",
        missing.len(),
        report.join("\n")
    );
}

#[test]
fn the_check_tells_a_plain_type_from_a_linked_one() {
    let header = r##"fn <a href="#tymethod.summarize" class="fn">summarize</a>(&amp;self, input: &amp;SummaryInput) -&gt; <a class="enum" href="x" title="enum core::option::Option">Option</a>&lt;SummaryOutput&gt;"##;
    assert_eq!(
        unexported(&text_of(header)),
        BTreeSet::from(["SummaryInput".to_owned(), "SummaryOutput".to_owned()])
    );
    let generic = r##"pub fn <a href="#method.tools" class="fn">tools</a>&lt;I, T, Fut&gt;(self, tools: I) -&gt; Self<div class="where">where I: <a class="trait" href="x">IntoIterator</a>&lt;Item = T&gt;, Fut::Output: <a class="trait" href="y">GateOutput</a></div>"##;
    let found = unexported(&text_of(generic));
    assert!(found.is_empty(), "{found:?} in {:?}", text_of(generic));
}
