//! What a message's HTML shows its reader and what it hides from them, for the checks that
//! weigh a stranger's mail as a page (`stranger`). Text only: nothing is fetched,
//! and only the styles that hide text are read (`rich` draws the message, from less).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use scraper::{ElementRef, Html, Node};

use super::on_web;

/// The most HTML read, and the most elements, style sheets and rules in it.
const MOST_BYTES: usize = 1_000_000;
const MOST_ELEMENTS: usize = 60_000;
const MOST_SHEET_BYTES: usize = 200_000;
const MOST_RULES: usize = 600;
/// Text this small (in pixels) can't be read.
const UNREADABLE: f32 = 2.0;

#[derive(Debug, Default)]
pub(super) struct Page {
    /// The text a reader sees.
    pub text: String,
    /// How many letters of words are in the message and nowhere in what a reader sees.
    pub hidden: usize,
    /// Its links with something to click on.
    pub links: Vec<PageLink>,
    /// The addresses of its pictures on the web.
    pub images: Vec<String>,
    /// A link drawn as a button.
    pub button: bool,
    pub tables: usize,
    /// How often its HTML sets a background.
    pub backgrounds: usize,
}

#[derive(Debug, Default)]
pub(super) struct PageLink {
    pub text: String,
    pub href: String,
    /// Holds a picture.
    pub pictured: bool,
}

type Rgb = [u8; 3];

/// How an element's text looks, as far as reading it goes.
#[derive(Clone)]
struct Look {
    hidden: bool,
    size: f32,
    /// `None`: see-through.
    ink: Option<Rgb>,
    /// `None`: a picture, so any color may show on it.
    paper: Option<Rgb>,
}

/// The properties read here: the rest is left out, so that what a sheet sets on every
/// element stays small however much the sender wrote in it.
const PROPERTIES: &[&str] = &[
    "background",
    "background-color",
    "background-image",
    "border-radius",
    "color",
    "display",
    "font-size",
    "height",
    "left",
    "max-height",
    "max-width",
    "mso-hide",
    "opacity",
    "overflow",
    "padding",
    "position",
    "text-indent",
    "top",
    "visibility",
    "width",
];
/// The most of a property's value kept.
const MOST_VALUE_BYTES: usize = 200;

type Styles = HashMap<&'static str, Rc<str>>;

enum Step<'a> {
    Text(&'a str, bool),
    Enter(ElementRef<'a>, Look),
    Leave(Option<usize>),
}

pub(super) fn read(html: &str) -> Page {
    let html = crate::mail::prefix(html, MOST_BYTES);
    let document = Html::parse_document(html);
    let sheet = sheet(&document);
    let lower = html.to_ascii_lowercase();
    let mut page = Page {
        backgrounds: lower.matches("background").count() + lower.matches("bgcolor").count(),
        ..Page::default()
    };
    let mut unseen = String::new();
    let mut link: Option<usize> = None;
    let mut entered = 0;
    let start = Look {
        hidden: false,
        size: 14.0,
        ink: Some([0; 3]),
        paper: Some([255; 3]),
    };
    let mut steps = vec![Step::Enter(document.root_element(), start)];
    while let Some(step) = steps.pop() {
        match step {
            Step::Text(text, seen) => {
                if seen { &mut page.text } else { &mut unseen }.push_str(text);
                if let Some(link) = link.and_then(|at| page.links.get_mut(at)) {
                    link.text.push_str(text);
                }
            }
            Step::Leave(outer) => link = outer,
            Step::Enter(element, outer) => {
                entered += 1;
                let value = element.value();
                let name = value.name();
                if entered > MOST_ELEMENTS || matches!(name, "style" | "title" | "head" | "script")
                {
                    continue;
                }
                let styles = styles(element, &sheet);
                let look = look(element, &styles, &outer);
                if matches!(
                    name,
                    "br" | "p" | "div" | "tr" | "td" | "li" | "h1" | "h2" | "h3" | "h4" | "table"
                ) {
                    page.text.push('\n');
                    unseen.push('\n');
                }
                let colored = value.attr("bgcolor").is_some()
                    || ["background", "background-color"]
                        .iter()
                        .any(|key| styles.contains_key(*key));
                page.tables += usize::from(name == "table");
                if link.is_some() && (colored || matches!(name, "button" | "table")) {
                    page.button = true;
                }
                if name == "img" {
                    if let Some(src) = value.attr("src").filter(|src| on_web(src)) {
                        page.images.push(src.trim().to_string());
                    }
                    if let Some(link) = link.and_then(|at| page.links.get_mut(at)) {
                        link.pictured = true;
                    }
                }
                if let ("a" | "area", Some(href)) = (name, value.attr("href")) {
                    let button = colored
                        || ["padding", "border-radius"]
                            .iter()
                            .any(|key| styles.contains_key(*key))
                        || value.attr("class").is_some_and(|class| {
                            let class = class.to_ascii_lowercase();
                            ["btn", "button", "cta"].iter().any(|w| class.contains(w))
                        });
                    page.button |= button;
                    steps.push(Step::Leave(link));
                    link = Some(page.links.len());
                    page.links.push(PageLink {
                        href: href.trim().to_string(),
                        ..PageLink::default()
                    });
                }
                let seen = !unreadable(&look);
                for child in element.children().rev() {
                    match child.value() {
                        Node::Text(text) => steps.push(Step::Text(text, seen)),
                        Node::Element(_) => {
                            if let Some(child) = ElementRef::wrap(child) {
                                steps.push(Step::Enter(child, look.clone()));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    let shown: HashSet<String> = long_words(&page.text).collect();
    page.hidden = long_words(&unseen)
        .filter(|word| !shown.contains(word))
        .map(|word| word.chars().count())
        .sum();
    // One with nothing to click on is no link to a reader; when none has, all count.
    if page.links.iter().any(clickable) {
        page.links.retain(clickable);
    }
    page
}

fn clickable(link: &PageLink) -> bool {
    link.pictured || !link.text.trim().is_empty()
}

/// The words of three letters and more, in lowercase.
fn long_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
}

fn unreadable(look: &Look) -> bool {
    look.hidden
        || look.size <= UNREADABLE
        || match (look.ink, look.paper) {
            (None, _) => true,
            (Some(ink), Some(paper)) => ink.iter().zip(paper).all(|(a, b)| a.abs_diff(b) <= 8),
            _ => false,
        }
}

fn look(element: ElementRef, styles: &Styles, outer: &Look) -> Look {
    let value = element.value();
    let style = |key: &str| styles.get(key).map(|value| &**value);
    let mut look = outer.clone();
    let clipped = style("overflow") == Some("hidden") || style("mso-hide") == Some("all");
    let far = |key: &str| {
        style(key)
            .and_then(|v| v.strip_prefix('-'))
            .is_some_and(|v| v.chars().take_while(char::is_ascii_digit).count() >= 3)
    };
    let nothing = |key: &str| {
        style(key)
            .is_some_and(|v| v == "0%" || !v.ends_with('%') && number(v).is_some_and(|n| n <= 1.0))
    };
    if style("display") == Some("none")
        || value.attr("hidden").is_some()
        || matches!(value.name(), "template" | "noscript")
        || matches!(style("visibility"), Some("hidden" | "collapse"))
        || style("opacity").and_then(number).is_some_and(|n| n <= 0.03)
        || clipped
            && ["max-height", "height", "max-width", "width"]
                .iter()
                .any(|key| nothing(key))
        || far("text-indent")
        || matches!(style("position"), Some("absolute" | "fixed")) && (far("left") || far("top"))
    {
        look.hidden = true;
    }
    if let Some(size) = style("font-size").and_then(|v| size(v, outer.size)) {
        look.size = size;
    }
    let ink = style("color").or(value.attr("color").filter(|_| value.name() == "font"));
    if let Some(ink) = ink.and_then(color) {
        look.ink = ink;
    }
    let behind = style("background").unwrap_or_default();
    if value.attr("background").is_some()
        || styles.contains_key("background-image")
        || behind.contains("url(")
        || behind.contains("gradient")
    {
        look.paper = None;
    } else if let Some(paper) = value
        .attr("bgcolor")
        .or(style("background-color"))
        .or(Some(behind).filter(|b| !b.is_empty()))
        .and_then(color)
    {
        // See-through lets what is behind it show.
        look.paper = paper.or(outer.paper);
    }
    look
}

/// A style's leading number.
fn number(value: &str) -> Option<f32> {
    let end = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    value[..end].parse().ok()
}

/// A font size in pixels, inside text of size `outer`.
fn size(value: &str, outer: f32) -> Option<f32> {
    let n = number(value)?;
    let unit = value.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match unit.trim() {
        "px" | "" => n,
        "pt" => n * 1.33,
        "em" => n * outer,
        "rem" => n * 16.0,
        "%" => n * outer / 100.0,
        _ => outer,
    })
}

/// A color as CSS or `bgcolor` writes it: `Some(None)` is see-through, `None` not a color
/// read here.
fn color(value: &str) -> Option<Option<Rgb>> {
    let value = value.trim().to_ascii_lowercase();
    let named = match value.as_str() {
        "transparent" => return Some(None),
        "white" => Some([255; 3]),
        "snow" => Some([255, 250, 250]),
        "ivory" => Some([255, 255, 240]),
        "whitesmoke" => Some([245; 3]),
        "black" => Some([0; 3]),
        "red" => Some([255, 0, 0]),
        _ => None,
    };
    if named.is_some() {
        return Some(named);
    }
    if let Some(parts) = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
    {
        let parts: Vec<f32> = parts
            .split(|c: char| c == ',' || c == '/' || c == ')' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .map_while(|part| part.parse().ok())
            .collect();
        let [r, g, b, alpha @ ..] = &parts[..] else {
            return None;
        };
        let clear = alpha.first().is_some_and(|a| *a <= 0.03);
        return Some((!clear).then_some([*r as u8, *g as u8, *b as u8]));
    }
    let hex = value.split_whitespace().next()?;
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pair = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    let one = |at: usize| u8::from_str_radix(&hex[at..at + 1].repeat(2), 16).ok();
    match hex.len() {
        6 | 8 => Some(Some([pair(0)?, pair(2)?, pair(4)?])),
        3 => Some(Some([one(0)?, one(1)?, one(2)?])),
        _ => None,
    }
}

/// What a style attribute or rule sets, in lowercase and without `!important`.
fn declared(css: &str, into: &mut Styles) {
    for part in css.split(';') {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let Some(key) = PROPERTIES.iter().find(|p| p.eq_ignore_ascii_case(key)) else {
            continue;
        };
        let value = crate::mail::prefix(value.trim(), MOST_VALUE_BYTES)
            .to_ascii_lowercase()
            .replace("!important", "");
        into.insert(key, value.trim().into());
    }
}

/// An element's styles: the sheet's for its name, classes and id, then its own.
fn styles(element: ElementRef, sheet: &HashMap<String, Styles>) -> Styles {
    let value = element.value();
    let mut found = Styles::new();
    if !sheet.is_empty() {
        let name = value.name();
        let classes = value.classes().take(6).flat_map(|class| {
            let class = class.to_ascii_lowercase();
            [format!(".{class}"), format!("{name}.{class}")]
        });
        let id = value.id().map(|id| format!("#{}", id.to_ascii_lowercase()));
        for key in std::iter::once(name.to_string()).chain(classes).chain(id) {
            if let Some(styles) = sheet.get(&key) {
                found.extend(styles.iter().map(|(k, v)| (*k, v.clone())));
            }
        }
    }
    if let Some(style) = value.attr("style") {
        declared(style, &mut found);
    }
    found
}

/// The message's style sheets, by selector: only those of one name, class or id, outside
/// `@media` and the like, that set something `look` reads.
fn sheet(document: &Html) -> HashMap<String, Styles> {
    const READ: &[&str] = &[
        "display",
        "visib",
        "font-size",
        "opacity",
        "color",
        "height",
        "background",
    ];
    let mut sheet: HashMap<String, Styles> = HashMap::new();
    let mut rules = 0;
    let styles = document
        .tree
        .nodes()
        .filter_map(ElementRef::wrap)
        .filter(|element| element.value().name() == "style")
        .take(12);
    for style in styles {
        let css: String = style.text().collect();
        let css = without_comments(crate::mail::prefix(&css, MOST_SHEET_BYTES));
        let mut rest = css.as_str();
        while let Some((selectors, after)) = rest.split_once('{') {
            let selectors = selectors.rsplit(';').next().unwrap_or(selectors).trim();
            let end = if selectors.starts_with('@') {
                block_end(after)
            } else {
                after.find('}').unwrap_or(after.len())
            };
            let body = &after[..end];
            rest = after.get(end + 1..).unwrap_or_default();
            if selectors.starts_with('@') || !READ.iter().any(|key| body.contains(key)) {
                continue;
            }
            let mut set = Styles::new();
            declared(body, &mut set);
            for selector in selectors.split(',').map(str::trim) {
                let simple = !selector.is_empty()
                    && selector
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '#' | '-' | '_'));
                if simple && rules < MOST_RULES {
                    rules += 1;
                    let styles = sheet.entry(selector.to_ascii_lowercase()).or_default();
                    styles.extend(set.iter().map(|(k, v)| (*k, v.clone())));
                }
            }
        }
    }
    sheet
}

/// Where a block's own `}` is in the text after its `{`.
fn block_end(text: &str) -> usize {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return at,
            '}' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

fn without_comments(css: &str) -> String {
    let mut kept = String::with_capacity(css.len());
    let mut rest = css;
    while let Some((before, after)) = rest.split_once("/*") {
        kept.push_str(before);
        rest = after.split_once("*/").map_or("", |(_, after)| after);
    }
    kept.push_str(rest);
    kept.replace("<!--", "").replace("-->", "")
}
