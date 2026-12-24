// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Prepares message bodies for the reading pane's rich `TextView`.
//!
//! - HTML mail is passed through [`display_html`], which drops what a mail
//!   client never shows (`<head>`, `<title>`, `<style>`, comments, hidden
//!   preheaders), inlines `cid:` images from the message's own parts as
//!   `data:` URLs, and replaces remote images with their alt text (remote
//!   content is blocked, as in Thunderbird, so opening a message never
//!   phones home or loads tracking pixels). Remote images the user chose
//!   to load (see [`remote_image_urls`]) are fetched by the app and passed
//!   back in as `data:` URLs too, so the view itself never makes requests.
//! - Plain-text mail is converted by [`text_to_html`]: escaped, URLs
//!   auto-linked, `>` quote runs as blockquotes, line breaks kept.

use bya_mime::html::{attr, decode_entities, for_each_visible, tokenize, Token};
use std::collections::HashMap;

/// Inline image parts of a message: Content-ID (without `<>`) →
/// (content type, bytes).
pub type InlineImages = HashMap<String, (String, Vec<u8>)>;

/// Escape text for HTML element content / attribute values.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// The HTML part to render, Thunderbird-style: the sender's `text/html`
/// part when one is present and not blank, unless the user picked
/// "Plain Text". `None` means show the plain-text part — which is also
/// what a plain-text-only message always gets, in both modes.
pub fn select_html(html: Option<&str>, plain_text_only: bool) -> Option<&str> {
    if plain_text_only {
        return None;
    }
    html.filter(|h| !h.trim().is_empty())
}

/// Sanitize an HTML body for display. See the module docs.
pub fn display_html(html: &str, inline: &InlineImages) -> String {
    let tokens = tokenize(html);
    let mut visible: Vec<Token<'_>> = Vec::with_capacity(tokens.len());
    for_each_visible(&tokens, |tok| visible.push(tok.clone()));
    let layout = layout_tables(&visible);
    let mut out = String::with_capacity(html.len());
    // Open (non-void) elements, for the blockquote fix-up below.
    let mut open: Vec<&str> = Vec::new();
    // Depth at which an auto-inserted <p> is open inside a blockquote.
    let mut auto_p: Option<usize> = None;
    let mut i = 0;
    while i < visible.len() {
        let tok = &visible[i];
        // `<div><br></div>`-style spacer blocks: adjacent blocks already get
        // a paragraph gap, and the rich view renders these far too tall.
        if let Some(skip) = spacer_block_len(&visible[i..]) {
            i += skip;
            continue;
        }
        // A <br> alone between two blocks only adds a tall empty line.
        if matches!(tok, Token::Tag { name, closing: false, .. } if name == "br")
            && between_blocks(&visible, i)
        {
            i += 1;
            continue;
        }
        let is_block = matches!(tok, Token::Tag { name, .. } if is_block_tag(name));
        let is_inline_content = match tok {
            Token::Text(t) => !t.trim().is_empty(),
            Token::Tag { name, .. } => !is_block_tag(name),
            Token::Other(_) => false,
        };
        // Inline content directly inside <blockquote> gets a <p>: bare
        // text with <br>s there renders with huge gaps in the rich view.
        if is_block {
            if auto_p.is_some_and(|d| d == open.len()) {
                out.push_str("</p>");
                auto_p = None;
            }
        } else if is_inline_content && auto_p.is_none() && open.last() == Some(&"blockquote") {
            out.push_str("<p>");
            auto_p = Some(open.len());
        }
        match tok {
            Token::Text(t) => out.push_str(t),
            Token::Tag {
                name,
                closing: false,
                attrs,
                ..
            } if name == "img" => {
                out.push_str(&image_replacement(attrs, inline));
            }
            // Forms, embeds, scripts, styles, and frames are inert or unsafe in a reader.
            Token::Tag { name, .. }
                if matches!(
                    name.as_str(),
                    "iframe"
                        | "frame"
                        | "embed"
                        | "object"
                        | "script"
                        | "style"
                        | "svg"
                        | "input"
                        | "button"
                        | "select"
                        | "option"
                        | "base"
                        | "meta"
                        | "link"
                        | "form"
                ) => {}
            // Layout-table scaffolding becomes plain blocks.
            Token::Tag { name, closing, .. } if layout[i] => match name.as_str() {
                "table" | "tr" | "td" | "th" | "caption" => {
                    out.push_str(if *closing { "</div>" } else { "<div>" })
                }
                _ => {} // tbody/thead/tfoot/colgroup/col
            },
            Token::Tag {
                name,
                closing,
                self_closing,
                attrs,
                ..
            } => out.push_str(&sanitize_tag(name, *closing, *self_closing, attrs)),
            Token::Other(_) => {}
        }
        if let Token::Tag {
            name,
            closing,
            self_closing,
            ..
        } = tok
        {
            if !*closing && !*self_closing && !bya_mime::html::is_void(name) {
                open.push(name.as_str());
            } else if *closing {
                if let Some(pos) = open.iter().rposition(|n| *n == name.as_str()) {
                    open.truncate(pos);
                }
            }
        }
        i += 1;
    }
    if auto_p.is_some() {
        out.push_str("</p>");
    }
    out
}

/// CSS injected before the sender's own styles for the WebKit renderer.
const WEB_BASE_CSS: &str = "\
html { -webkit-text-size-adjust: 100%; }
body { margin: 0; padding: 0; background-color: #ffffff; color: #111111; }
img { max-width: 100%; height: auto; }
";

/// Content-Security-Policy for the embedded renderer: no script, no
/// network requests (images/styles/fonts must be inlined as `data:`),
/// no frames, forms or base URL changes.
const WEB_CSP: &str = "default-src 'none'; script-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; media-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'";

fn safe_ctype(ctype: &str) -> &'static str {
    match ctype.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/bmp" => "image/bmp",
        _ => "image/png",
    }
}

fn data_url(ctype: &str, data: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        safe_ctype(ctype),
        bya_mime::b64_encode(data).replace(['\r', '\n'], "")
    )
}

/// Resolve a `src` (cid:, data: or a fetched remote URL) to a data URL.
fn resolved_image_url(src: &str, images: &InlineImages) -> Option<String> {
    let src = decode_entities(src.trim());
    let src = src.trim();
    if let Some(cid) = src
        .strip_prefix("cid:")
        .or_else(|| src.strip_prefix("CID:"))
    {
        let cid = cid.trim_matches(['<', '>']);
        if let Some((ctype, data)) = images.get(cid) {
            return Some(data_url(ctype, data));
        }
    } else if src.starts_with("data:image/") {
        return Some(src.to_string());
    } else if let Some((ctype, data)) = remote_url(src).and_then(|u| images.get(&u)) {
        return Some(data_url(ctype, data));
    }
    None
}

fn find_ci(hay: &str, needle: &[u8]) -> Option<usize> {
    hay.as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

/// Inline fetched images referenced by CSS `url(...)` (backgrounds, buttons).
fn rewrite_css_urls(css: &str, inline: &InlineImages) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(pos) = find_ci(rest, b"url(") {
        out.push_str(&rest[..pos + 4]);
        let after = &rest[pos + 4..];
        let Some(close) = after.find(')') else {
            out.push_str(after);
            return out;
        };
        let raw = &after[..close];
        let inner = raw.trim().trim_matches(['"', '\'']);
        if let Some(url) = resolved_image_url(inner, inline) {
            out.push('"');
            out.push_str(&url);
            out.push('"');
        } else {
            out.push_str(raw);
        }
        out.push(')');
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Parse raw attribute text into `(name, value, has_value)`, decoding
/// character references in values. Names are lowercased.
fn parse_tag_attrs(attrs: &str) -> Vec<(String, String, bool)> {
    let b = attrs.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let ks = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if ks == i {
            i += 1;
            continue;
        }
        let key = attrs[ks..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        let mut has_value = false;
        if i < b.len() && b[i] == b'=' {
            has_value = true;
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                i = vs;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = decode_entities(&attrs[vs..i.min(b.len())]);
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = decode_entities(&attrs[vs..i]);
            }
        }
        out.push((key, value, has_value));
    }
    out
}

/// Emit one sanitized attribute for the embedded HTML renderer.
fn web_attr(name: &str, value: &str, has_value: bool, inline: &InlineImages) -> String {
    if name.starts_with("on")
        || matches!(
            name,
            "srcdoc" | "srcset" | "ping" | "formaction" | "nonce" | "integrity"
        )
    {
        return String::new();
    }
    if name == "href" || name == "xlink:href" {
        let lower = value.trim().to_ascii_lowercase();
        let ok = lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("mailto:")
            || lower.starts_with("tel:")
            || lower.starts_with("sms:")
            || lower.starts_with("webcal://")
            || lower.starts_with('#');
        if !ok {
            return String::new();
        }
        if name == "xlink:href" {
            return String::new();
        }
    }
    if name == "target" && value.eq_ignore_ascii_case("_blank") {
        return String::new();
    }
    let value = if name == "style" {
        rewrite_css_urls(value, inline)
    } else if name == "background" {
        resolved_image_url(value, inline).unwrap_or_else(|| value.to_string())
    } else {
        value.to_string()
    };
    if has_value {
        format!(" {name}=\"{}\"", escape(&value))
    } else {
        format!(" {name}")
    }
}

/// Render one `<img>` for the embedded renderer, preserving its classes,
/// styles and dimensions while inlining cid:/remote bytes.
fn web_image(attrs: &str, inline: &InlineImages) -> String {
    if is_tracking_pixel(attrs) {
        return String::new();
    }
    let parsed = parse_tag_attrs(attrs);
    let src = parsed
        .iter()
        .find(|(k, _, _)| k == "src")
        .map(|(_, v, _)| v.as_str())
        .unwrap_or("");
    let alt = parsed
        .iter()
        .find(|(k, _, _)| k == "alt")
        .map(|(_, v, _)| v.trim().to_string())
        .unwrap_or_default();
    let Some(url) = resolved_image_url(src, inline) else {
        if alt.is_empty() {
            return String::new();
        }
        return format!(
            "<span class=\"bya-blocked-image\" style=\"display:inline-block;padding:1px 5px;border:1px solid #c8c8c8;border-radius:4px;color:#666;font-size:12px;\">[{}]</span>",
            escape(&alt)
        );
    };
    let mut out = String::from("<img");
    let mut has_src = false;
    for (name, value, has_value) in parsed {
        if name == "src" {
            out.push_str(&format!(" src=\"{}\"", escape(&url)));
            has_src = true;
            continue;
        }
        out.push_str(&web_attr(&name, &value, has_value, inline));
    }
    if !has_src {
        out.push_str(&format!(" src=\"{}\"", escape(&url)));
    }
    out.push('>');
    out
}

/// Build a complete standalone HTML document that keeps the sender's
/// styling and layout (tables, inline CSS, `<style>` blocks) for a real
/// browser engine (WKWebView). Remote bytes the app did not load are
/// replaced with alt placeholders; a strict CSP keeps the view offline.
pub fn display_html_web(html: &str, inline: &InlineImages) -> String {
    const DROP_TREE: [&str; 12] = [
        "script",
        "iframe",
        "frame",
        "frameset",
        "object",
        "embed",
        "applet",
        "title",
        "template",
        "base",
        "link",
        "meta",
    ];
    const DROP_TAG: [&str; 10] = [
        "form", "input", "button", "select", "option", "textarea", "video", "audio", "source",
        "track",
    ];
    let tokens = tokenize(html);
    let mut body = String::with_capacity(html.len() + 1024);
    let mut body_attrs_out = String::new();
    let mut skip: Option<(String, usize)> = None;
    let mut in_style = false;
    for tok in &tokens {
        if let Some((skip_name, depth)) = skip.as_mut() {
            if let Token::Tag {
                name,
                closing,
                self_closing,
                ..
            } = tok
            {
                if name == skip_name {
                    if *closing {
                        *depth = depth.saturating_sub(1);
                        if *depth == 0 {
                            skip = None;
                        }
                    } else if !*self_closing {
                        *depth += 1;
                    }
                }
            }
            continue;
        }
        match tok {
            Token::Other(_) => {}
            Token::Text(t) => {
                if in_style {
                    body.push_str(&rewrite_css_urls(t, inline));
                } else {
                    body.push_str(t);
                }
            }
            Token::Tag {
                name,
                closing,
                self_closing,
                attrs,
                ..
            } => {
                let name = name.as_str();
                if name == "style" && !*closing {
                    in_style = true;
                    body.push_str("<style>");
                    continue;
                }
                if name == "style" && *closing {
                    in_style = false;
                    body.push_str("</style>");
                    continue;
                }
                if DROP_TREE.contains(&name) {
                    if !*closing && !*self_closing && !bya_mime::html::is_void(name) {
                        skip = Some((name.to_string(), 1));
                    }
                    continue;
                }
                if name == "body" && !*closing {
                    for (k, v, hv) in parse_tag_attrs(attrs) {
                        body_attrs_out.push_str(&web_attr(&k, &v, hv, inline));
                    }
                    continue;
                }
                if DROP_TAG.contains(&name) || matches!(name, "html" | "head" | "body") {
                    continue;
                }
                if *closing {
                    if !bya_mime::html::is_void(name) {
                        body.push_str(&format!("</{name}>"));
                    }
                    continue;
                }
                if name == "img" {
                    body.push_str(&web_image(attrs, inline));
                    continue;
                }
                body.push('<');
                body.push_str(name);
                for (k, v, hv) in parse_tag_attrs(attrs) {
                    body.push_str(&web_attr(&k, &v, hv, inline));
                }
                body.push('>');
            }
        }
    }
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"light\"><meta http-equiv=\"Content-Security-Policy\" content=\"{WEB_CSP}\"><style>{WEB_BASE_CSS}</style></head><body{body_attrs_out}>{body}</body></html>"
    )
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "tbody"
            | "thead"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "blockquote"
            | "pre"
            | "hr"
            | "center"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "main"
            | "figure"
            | "figcaption"
            | "address"
    )
}

/// Whether the nearest non-blank tokens on both sides of `i` are block tags.
fn between_blocks(toks: &[Token<'_>], i: usize) -> bool {
    let blank = |t: &Token<'_>| matches!(t, Token::Text(x) if x.trim().is_empty());
    let block =
        |t: Option<&Token<'_>>| matches!(t, Some(Token::Tag { name, .. }) if is_block_tag(name));
    block(toks[..i].iter().rev().find(|t| !blank(t)))
        && block(toks[i + 1..].iter().find(|t| !blank(t)))
}

/// If `toks` starts with `<div|p ...>` holding only `<br>`s / whitespace /
/// `&nbsp;` before its close tag, the number of tokens to skip.
fn spacer_block_len(toks: &[Token<'_>]) -> Option<usize> {
    let Some(Token::Tag {
        name,
        closing: false,
        ..
    }) = toks.first()
    else {
        return None;
    };
    if name != "div" && name != "p" {
        return None;
    }
    let mut saw_br = false;
    for (j, t) in toks.iter().enumerate().skip(1) {
        match t {
            Token::Text(x) if x.replace("&nbsp;", " ").trim().is_empty() => {}
            Token::Tag {
                name: n,
                closing: false,
                ..
            } if n == "br" => saw_br = true,
            Token::Tag {
                name: n,
                closing: true,
                ..
            } if n == name => return saw_br.then_some(j + 1),
            _ => return None,
        }
    }
    None
}

const TABLE_PARTS: [&str; 9] = [
    "table", "tbody", "thead", "tfoot", "tr", "td", "th", "caption", "colgroup",
];

/// For each token, whether it is part of a *layout* table: one whose cells
/// hold block content (headings, paragraphs, lists, nested tables...), the
/// way HTML newsletters position things. Such tables are unwrapped; tables
/// of plain cells (receipts, data) keep rendering as tables.
fn layout_tables(tokens: &[Token<'_>]) -> Vec<bool> {
    const BLOCKS: [&str; 18] = [
        "p",
        "div",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "ul",
        "ol",
        "li",
        "table",
        "blockquote",
        "pre",
        "hr",
        "center",
        "section",
        "img",
    ];
    let mut owner: Vec<Option<usize>> = vec![None; tokens.len()];
    let mut is_layout: Vec<bool> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        let Token::Tag {
            name,
            closing,
            attrs,
            ..
        } = tok
        else {
            continue;
        };
        let name = name.as_str();
        if name == "table" && !closing {
            if let Some(&parent) = stack.last() {
                is_layout[parent] = true;
            }
            let presentational =
                attr(attrs, "role").is_some_and(|r| r.eq_ignore_ascii_case("presentation"));
            is_layout.push(presentational);
            stack.push(is_layout.len() - 1);
            owner[i] = stack.last().copied();
            continue;
        }
        if TABLE_PARTS.contains(&name) || name == "col" {
            owner[i] = stack.last().copied();
            if name == "table" && *closing {
                stack.pop();
            }
            continue;
        }
        if !closing && BLOCKS.contains(&name) {
            if let Some(&t) = stack.last() {
                is_layout[t] = true;
            }
        }
    }
    owner
        .into_iter()
        .map(|o| o.is_some_and(|t| is_layout[t]))
        .collect()
}

/// Most remote images fetched for one message.
pub const MAX_REMOTE_IMAGES: usize = 100;

/// Pixel size from a `width`/`height` attribute (`"600"`, `"600px"`, `"1 PX"`).
fn parse_px(raw: &str) -> Option<f32> {
    let v = raw.trim().to_ascii_lowercase();
    let v = v.strip_suffix("px").unwrap_or(&v).trim();
    let f = v.parse::<f32>().ok()?;
    f.is_finite().then_some(f)
}

fn dim(attrs: &str, name: &str) -> Option<f32> {
    attr(attrs, name).and_then(|v| parse_px(&v))
}

/// Parse a CSS property value from an inline `style="..."` attribute.
fn style_prop(attrs: &str, prop: &str) -> Option<String> {
    let style = attr(attrs, "style")?;
    for decl in style.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case(prop) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// Tracking pixels and spacers (≤ 2 px in either dimension, or invisible CSS).
fn is_tracking_pixel(attrs: &str) -> bool {
    if dim(attrs, "width").is_some_and(|w| w <= 2.0)
        || dim(attrs, "height").is_some_and(|h| h <= 2.0)
    {
        return true;
    }
    for prop in ["width", "height", "max-width", "max-height"] {
        if style_prop(attrs, prop)
            .and_then(|v| parse_px(&v))
            .is_some_and(|px| px <= 2.0)
        {
            return true;
        }
    }
    if style_prop(attrs, "opacity")
        .and_then(|v| v.parse::<f32>().ok())
        .is_some_and(|o| o.is_finite() && o <= 0.0)
    {
        return true;
    }
    if style_prop(attrs, "display").is_some_and(|v| v.eq_ignore_ascii_case("none"))
        || style_prop(attrs, "visibility").is_some_and(|v| v.eq_ignore_ascii_case("hidden"))
    {
        return true;
    }
    false
}

/// Emit a sanitized HTML tag using an explicit allowlist of safe elements
/// and attributes (stripping all `on*` handlers and unsafe URL schemes).
fn sanitize_tag(name: &str, closing: bool, self_closing: bool, attrs: &str) -> String {
    let allowed = matches!(
        name,
        "a" | "b"
            | "blockquote"
            | "br"
            | "caption"
            | "center"
            | "code"
            | "col"
            | "colgroup"
            | "dd"
            | "del"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "font"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "hr"
            | "i"
            | "ins"
            | "li"
            | "mark"
            | "ol"
            | "p"
            | "pre"
            | "q"
            | "s"
            | "small"
            | "span"
            | "strong"
            | "sub"
            | "sup"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "u"
            | "ul"
    );
    if !allowed {
        return String::new();
    }
    if closing {
        return format!("</{name}>");
    }
    let mut out = format!("<{name}");
    if name == "a" {
        if let Some(href) = attr(attrs, "href") {
            let h = href.trim();
            let lower = h.to_ascii_lowercase();
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("mailto:")
            {
                out.push_str(&format!(" href=\"{}\"", escape(h)));
            }
        }
    }
    if matches!(name, "td" | "th") {
        for a in ["colspan", "rowspan"] {
            if let Some(v) = attr(attrs, a) {
                if let Ok(n) = v.trim().parse::<u32>() {
                    out.push_str(&format!(" {a}=\"{n}\""));
                }
            }
        }
    }
    if let Some(align) = attr(attrs, "align") {
        let a = align.trim().to_ascii_lowercase();
        if matches!(a.as_str(), "left" | "center" | "right" | "justify") {
            out.push_str(&format!(" align=\"{a}\""));
        }
    }
    if self_closing && bya_mime::html::is_void(name) {
        out.push_str(" />");
    } else {
        out.push('>');
    }
    out
}

/// Absolute http(s) URL for a remote `src` (protocol-relative → https).
fn remote_url(src: &str) -> Option<String> {
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Some(src.to_string())
    } else if src.starts_with("//") {
        Some(format!("https:{src}"))
    } else {
        None
    }
}

/// Remote images a message would load if allowed: visible `<img>`s with
/// http(s) sources, deduplicated, tracking pixels excluded (they are
/// invisible, so loading them would only tell the sender the mail was
/// read), capped at [`MAX_REMOTE_IMAGES`].
pub fn remote_image_urls(html: &str) -> Vec<String> {
    let tokens = tokenize(html);
    let mut out: Vec<String> = Vec::new();
    for_each_visible(&tokens, |tok| {
        if let Token::Tag {
            name,
            closing: false,
            attrs,
            ..
        } = tok
        {
            if name == "img" && !is_tracking_pixel(attrs) {
                if let Some(url) = attr(attrs, "src").and_then(|s| remote_url(s.trim())) {
                    if out.len() < MAX_REMOTE_IMAGES && !out.contains(&url) {
                        out.push(url);
                    }
                }
            }
        }
    });
    out
}

/// `images` holds resolved image bytes keyed by Content-ID (for `cid:`
/// sources) or by absolute URL (remote images the user chose to load).
fn image_replacement(attrs: &str, images: &InlineImages) -> String {
    let src = attr(attrs, "src").unwrap_or_default();
    let src = src.trim();
    let alt = attr(attrs, "alt")
        .map(|a| a.trim().to_string())
        .unwrap_or_default();
    if is_tracking_pixel(attrs) {
        return String::new();
    }
    let size_attrs = ["width", "height"]
        .iter()
        .filter_map(|n| dim(attrs, n).map(|v| format!(" {n}=\"{}\"", v.round() as i64)))
        .collect::<String>();
    let alt_attr = format!(" alt=\"{}\"", escape(&alt));
    let as_data_url = |ctype: &str, data: &[u8]| {
        let safe_ctype = match ctype.trim().to_ascii_lowercase().as_str() {
            "image/png" => "image/png",
            "image/jpeg" | "image/jpg" => "image/jpeg",
            "image/gif" => "image/gif",
            "image/webp" => "image/webp",
            "image/bmp" => "image/bmp",
            _ => "image/png",
        };
        format!(
            "<img src=\"data:{};base64,{}\"{}{}>",
            safe_ctype,
            bya_mime::b64_encode(data).replace(['\r', '\n'], ""),
            alt_attr,
            size_attrs
        )
    };
    if let Some(cid) = src
        .strip_prefix("cid:")
        .or_else(|| src.strip_prefix("CID:"))
    {
        let cid = decode_entities(cid);
        let cid = cid.trim_matches(['<', '>']);
        if let Some((ctype, data)) = images.get(cid) {
            return as_data_url(ctype, data);
        }
    } else if src.starts_with("data:image/") {
        return format!("<img src=\"{}\"{}{}>", escape(src), alt_attr, size_attrs);
    } else if let Some((ctype, data)) = remote_url(src).and_then(|u| images.get(&u)) {
        return as_data_url(ctype, data);
    }
    // Remote (blocked or failed) or missing: show the alt text, if any.
    if alt.is_empty() {
        String::new()
    } else {
        format!("[{}]", escape(&alt))
    }
}

/// Convert a plain-text body to HTML for the rich view (iterative with
/// bounded quote nesting so deeply quoted messages cannot overflow the stack).
pub fn text_to_html(text: &str) -> String {
    const MAX_QUOTE_DEPTH: usize = 24;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut String| {
        if !para.is_empty() {
            out.push_str("<p>");
            out.push_str(&para.join("<br>"));
            out.push_str("</p>");
            para.clear();
        }
    };
    let set_depth = |target: usize, depth: &mut usize, para: &mut Vec<String>, out: &mut String| {
        let target = target.min(MAX_QUOTE_DEPTH);
        if target == *depth {
            return;
        }
        flush(para, out);
        while *depth < target {
            out.push_str("<blockquote>");
            *depth += 1;
        }
        while *depth > target {
            out.push_str("</blockquote>");
            *depth -= 1;
        }
    };
    for raw_line in text.lines() {
        let mut rest = raw_line;
        let mut q = 0usize;
        while let Some(after) = rest.trim_start().strip_prefix('>') {
            q += 1;
            rest = after.strip_prefix(' ').unwrap_or(after);
            if q >= MAX_QUOTE_DEPTH {
                break;
            }
        }
        set_depth(q, &mut depth, &mut para, &mut out);
        if rest.trim().is_empty() {
            flush(&mut para, &mut out);
        } else {
            para.push(line_to_html(rest));
        }
    }
    flush(&mut para, &mut out);
    set_depth(0, &mut depth, &mut para, &mut out);
    out
}

/// Escape one line, keep leading indentation, auto-link URLs.
fn line_to_html(line: &str) -> String {
    let indent = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum::<usize>();
    let mut out = "&nbsp;".repeat(indent);
    let line = line.trim_start_matches([' ', '\t']);
    let mut last = 0;
    for (range, href) in find_urls(line) {
        out.push_str(&escape(&line[last..range.start]));
        let shown = &line[range.clone()];
        out.push_str(&format!(
            "<a href=\"{}\">{}</a>",
            escape(&href),
            escape(shown)
        ));
        last = range.end;
    }
    out.push_str(&escape(&line[last..]));
    out
}

/// URLs in plain text (`http://`, `https://`, `www.`, `mailto:`), with
/// trailing sentence punctuation and unbalanced closers stripped.
pub fn find_urls(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    let mut pos = 0;
    while pos < text.len() {
        let found = ["https://", "http://", "www.", "mailto:"]
            .iter()
            .filter_map(|p| lower[pos..].find(p).map(|i| pos + i))
            .min();
        let Some(start) = found else { break };
        // Must start at a word boundary (not inside "awww.").
        if start > 0
            && text[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric())
        {
            pos = start + 1;
            continue;
        }
        let tail = &text[start..];
        let mut end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(tail.len());
        while let Some(last) = tail[..end].chars().next_back() {
            let strip = match last {
                '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
                ')' => tail[..end].matches('(').count() < tail[..end].matches(')').count(),
                ']' => tail[..end].matches('[').count() < tail[..end].matches(']').count(),
                '}' => true,
                _ => false,
            };
            if !strip {
                break;
            }
            end -= last.len_utf8();
        }
        let shown = &tail[..end];
        let min_len = if shown.to_ascii_lowercase().starts_with("www.") {
            5
        } else {
            9
        };
        if shown.len() >= min_len {
            let href = if shown.to_ascii_lowercase().starts_with("www.") {
                format!("http://{shown}")
            } else {
                shown.to_string()
            };
            out.push((start..start + end, href));
        }
        pos = start + end.max(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_newsletter_markup() {
        let html = r#"<!DOCTYPE html><html><head><title>Weekly</title><style>p{}</style></head>
            <body><!--[if mso]><p>mso</p><![endif]--><div style="display:none">preheader</div>
            <a href="https://x.example/c?u=1&amp;v=2"><img src="https://cdn.example/logo.png" alt="Logo" width="120"></a>
            <img src="https://t.example/o.gif" width="1" height="1" alt="">
            <img src="cid:chart@x" alt="Chart"><img src="https://cdn.example/no-alt.png">
            <p>Hi</p><iframe src="https://evil.example"></iframe></body></html>"#;
        let mut inline = InlineImages::new();
        inline.insert("chart@x".into(), ("image/png".into(), vec![1, 2, 3]));
        let out = display_html(html, &inline);
        assert!(
            !out.contains("Weekly") && !out.contains("preheader") && !out.contains("mso"),
            "{out}"
        );
        assert!(
            out.contains(r#"<a href="https://x.example/c?u=1&amp;v=2">[Logo]</a>"#),
            "{out}"
        );
        assert!(
            !out.contains("t.example") && !out.contains("no-alt") && !out.contains("iframe"),
            "{out}"
        );
        assert!(
            out.contains(r#"<img src="data:image/png;base64,AQID" alt="Chart">"#),
            "{out}"
        );
        assert!(out.contains("<p>Hi</p>"), "{out}");
    }

    #[test]
    fn remote_images_listed_and_substituted_once_loaded() {
        let html = r#"<head><img src="https://x.example/head.png"></head>
            <img src="https://cdn.example/a.png" alt="A" width="600">
            <img src="//cdn.example/b.gif"><img src="https://cdn.example/a.png">
            <img src="https://t.example/open.gif" width="1" height="1">
            <img src="cid:c@x"><div style="display:none"><img src="https://x.example/hidden.png"></div>"#;
        assert_eq!(
            remote_image_urls(html),
            vec!["https://cdn.example/a.png", "https://cdn.example/b.gif"]
        );
        let mut images = InlineImages::new();
        images.insert(
            "https://cdn.example/a.png".into(),
            ("image/png".into(), vec![1, 2, 3]),
        );
        let out = display_html(html, &images);
        assert!(
            out.contains(r#"<img src="data:image/png;base64,AQID" alt="A" width="600">"#),
            "{out}"
        );
        assert!(!out.contains("b.gif") && !out.contains("open.gif"), "{out}");
    }

    #[test]
    fn unwraps_layout_tables_keeps_data_tables() {
        let html = "<table role=presentation><tr><td><h1>Hi</h1><p>x</p></td></tr></table>\
                    <table><tr><td>Item</td><td>$1</td></tr></table>\
                    <table><tr><td><table><tr><td>a</td></tr></table></td></tr></table>";
        let out = display_html(html, &InlineImages::new());
        assert!(
            out.starts_with("<div><div><div><h1>Hi</h1><p>x</p></div></div></div>"),
            "{out}"
        );
        assert!(
            out.contains("<table><tr><td>Item</td><td>$1</td></tr></table>"),
            "{out}"
        );
        // Outer table holds a nested table → layout; inner stays a table.
        assert!(
            out.ends_with("<div><div><div><table><tr><td>a</td></tr></table></div></div></div>"),
            "{out}"
        );
    }

    #[test]
    fn blockquote_inline_runs_get_paragraphs_and_spacers_drop() {
        let out = display_html(
            "<div>x</div><div><br></div><div>y</div><br><blockquote>a<br>b<p>c</p>d</blockquote>",
            &InlineImages::new(),
        );
        assert_eq!(
            out,
            "<div>x</div><div>y</div><blockquote><p>a<br>b</p><p>c</p><p>d</p></blockquote>"
        );
    }

    #[test]
    fn text_to_html_links_quotes_and_escapes() {
        let html = text_to_html("Hi <b>,\nsee https://x.example/a_(b) and (www.y.example).\n\n> quoted https://q.example\n> more\n\n  indented");
        assert!(html.contains("Hi &lt;b&gt;,<br>see <a href=\"https://x.example/a_(b)\">https://x.example/a_(b)</a> and (<a href=\"http://www.y.example\">www.y.example</a>)."), "{html}");
        assert!(html.contains("<blockquote><p>quoted <a href=\"https://q.example\">https://q.example</a><br>more</p></blockquote>"), "{html}");
        assert!(html.contains("<p>&nbsp;&nbsp;indented</p>"), "{html}");
    }

    #[test]
    fn url_detection_edges() {
        let urls: Vec<String> =
            find_urls("x https://a.example/p?q=1&r=2. awww.no http:// mailto:me@x.example,")
                .into_iter()
                .map(|(_, h)| h)
                .collect();
        assert_eq!(
            urls,
            vec!["https://a.example/p?q=1&r=2", "mailto:me@x.example"]
        );
    }

    #[test]
    fn web_document_keeps_css_tables_and_blocks_network() {
        let html = r##"<!DOCTYPE html><html><head><title>Zap</title>
            <style>.hero{background:url(https://cdn.example/hero.jpg) center/cover;color:#fff}</style>
            <script>alert(1)</script></head>
            <body style="margin:0;background:#f4f4f4" onload="evil()">
            <table width="600" role="presentation" cellpadding="0" style="border:1px solid #ddd">
              <tr><td bgcolor="#ff6600" style="padding:12px"><a href="https://zap.example/x?a=1&amp;b=2" target="_blank" onclick="evil()">
                <img src="cid:logo@x" alt="Zap" width="120" style="display:block"></a>
                <img src="https://cdn.example/photo.jpg" alt="Foto" class="pic">
                <img src="https://t.example/o.gif" width="1" height="1">
              </td></tr>
            </table><iframe src="https://evil.example"></iframe></body></html>"##;
        let mut inline = InlineImages::new();
        inline.insert("logo@x".into(), ("image/png".into(), vec![1, 2, 3]));
        inline.insert(
            "https://cdn.example/hero.jpg".into(),
            ("image/jpeg".into(), vec![4, 5]),
        );
        let out = display_html_web(html, &inline);
        assert!(out.starts_with("<!DOCTYPE html>"), "{out}");
        assert!(out.contains("Content-Security-Policy"), "{out}");
        assert!(!out.contains("alert(1)") && !out.contains("evil()"), "{out}");
        assert!(!out.contains("t.example") && !out.contains("iframe"), "{out}");
        assert!(!out.contains("target=\"_blank\"") && !out.contains("onload"), "{out}");
        assert!(
            out.contains("style=\"margin:0;background:#f4f4f4\""),
            "{out}"
        );
        assert!(out.contains("<table width=\"600\" role=\"presentation\" cellpadding=\"0\""), "{out}");
        assert!(out.contains("bgcolor=\"#ff6600\""), "{out}");
        assert!(out.contains("href=\"https://zap.example/x?a=1&amp;b=2\""), "{out}");
        assert!(out.contains("src=\"data:image/png;base64,AQID\""), "{out}");
        assert!(out.contains("[Foto]"), "{out}");
        assert!(
            out.contains("url(\"data:image/jpeg;base64,BAU=\")"),
            "{out}"
        );
        // Sender <style> survives.
        assert!(out.contains(".hero{"), "{out}");
    }

    #[test]
    fn html_selected_only_when_present_and_not_plain_mode() {
        // HTML part present → rendered (default mode).
        assert_eq!(select_html(Some("<p>hi</p>"), false), Some("<p>hi</p>"));
        // Plain-text override → plain part, even with an HTML part.
        assert_eq!(select_html(Some("<p>hi</p>"), true), None);
        // Plain-only message → stays plain in both modes.
        assert_eq!(select_html(None, false), None);
        assert_eq!(select_html(None, true), None);
        // A blank HTML part does not shadow a real plain part.
        assert_eq!(select_html(Some("  \n"), false), None);
    }
}
