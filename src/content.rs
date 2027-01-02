//! Readable text extraction for the optional raw-content results.
//!
//! This is not a full readability implementation: it takes the largest of the
//! article/main containers, falls back to the body, drops script and style
//! text, and normalises the whitespace, which is enough for an agent to read
//! the page behind a search result.
//!
//! Block boundaries (paragraphs, headings, list items, table rows, `<br>`)
//! become line breaks, and `<pre>` blocks keep their own lines and
//! indentation, so code, configuration files and lists stay usable.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use scraper::{ElementRef, Html};

mod chunker;
mod document;

pub use chunker::{ChunkKind, ContentChunk, chunk_html, chunk_markdown};
pub use document::{RenderedDocument, render_document};

/// Longest text returned per page, in characters, unless the caller asks for
/// a different limit.
const MAX_CHARS: usize = 4_000;

/// Elements whose text is markup or scripting rather than readable content.
const NON_CONTENT: &[&str] = &["script", "style", "template", "noscript"];

/// Deepest element nesting [`parse_html`] accepts, the depth browsers use.
pub const MAX_HTML_DEPTH: usize = 512;

/// Parses served HTML, refusing excessive nesting and attribute counts.
///
/// The parser searches its open elements on most tags and a tag's attributes
/// on each new one, so hostile markup can cost quadratic time.
pub fn parse_html(body: &str) -> Result<Html, String> {
    nesting::check(body)?;
    Ok(Html::parse_document(body))
}

/// Parses running at once in the process, whichever endpoint asked.
static PARSERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Runs parsing work on the blocking pool under the process-wide limit.
pub(crate) async fn run_parser<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let permit = PARSERS
        .acquire()
        .await
        .map_err(|_| "the page could not be processed".to_string())?;
    tokio::task::spawn_blocking(move || {
        // Owned by the work: a caller that gives up does not stop the parse.
        let _permit = permit;
        work()
    })
    .await
    // A join error can carry the panic payload; keep it out of the answer.
    .map_err(|_| "the page could not be processed".to_string())
}

/// A linear estimate of how deeply the parser will nest a document.
mod nesting {
    use super::MAX_HTML_DEPTH;

    /// Most formatting elements a document may make the parser reopen. Each new
    /// block reopens every unclosed `<b>`, so few bytes can create many elements.
    const MAX_REOPENED_ELEMENTS: usize = 100_000;

    /// Most attributes on one tag. The tokenizer compares each new attribute
    /// with all earlier ones, end tags and unterminated tags included.
    const MAX_TAG_ATTRIBUTES: usize = 256;

    /// Most attributes on all `<html>` and `<body>` tags together, which the
    /// parser merges into one element each.
    const MAX_ROOT_ATTRIBUTES: usize = 512;

    /// Checks the nesting of `body` in one pass, without building a tree.
    pub(super) fn check(body: &str) -> Result<(), String> {
        let bytes = body.as_bytes();
        let mut framesets = Framesets::default();
        let mut open = OpenElements::default();
        let mut roots = RootAttributes::default();
        let mut at = 0;
        while let Some(found) = find_byte(bytes, b'<', at) {
            open.text(&bytes[at..found])?;
            let rest = &bytes[found..];
            let Some(&next) = rest.get(1) else { break };
            at = if rest.starts_with(b"<!--") {
                comment_end(bytes, found + 4)
            } else if rest.starts_with(b"<![CDATA[") && open.in_foreign_element() {
                find(bytes, b"]]>", found + 9).map_or(bytes.len(), |end| end + 3)
            } else if next.is_ascii_alphabetic() {
                let Some((tag, end)) = Tag::read(bytes, found + 1)? else {
                    break;
                };
                roots.add(&tag)?;
                if tag.name.eq_ignore_ascii_case(b"frameset") {
                    framesets.start(bytes, found)?;
                }
                match open.start(&tag)? {
                    Content::Markup => end,
                    Content::Raw => raw_text_end(bytes, end, tag.name)?,
                    Content::Plaintext => break,
                }
            } else if next == b'/' && rest.get(2).is_some_and(u8::is_ascii_alphabetic) {
                let Some((tag, end)) = Tag::read(bytes, found + 2)? else {
                    break;
                };
                open.end(&tag)?;
                end
            } else if matches!(next, b'!' | b'?' | b'/') {
                find_byte(bytes, b'>', found + 2).map_or(bytes.len(), |end| end + 1)
            } else {
                open.text(b"<")?;
                found + 1
            };
        }
        Ok(())
    }

    /// Most `<frameset>` tags a document may hold, nested or not.
    const MAX_FRAMESETS: usize = MAX_HTML_DEPTH / 2;

    /// Most times a document is read again from a frameset that the earlier
    /// readings missed; each reading costs a full pass.
    const MAX_FRAMESET_READINGS: usize = 8;

    /// The framesets of a document.
    ///
    /// A frameset makes the parser ignore nearly every other tag, so what the
    /// stack of open elements says about the nesting below it would be wrong.
    #[derive(Default)]
    struct Framesets {
        /// Where the tags lie if the first one takes effect, in order.
        tags: Option<Vec<usize>>,
        counted_literally: bool,
        readings: usize,
    }

    impl Framesets {
        /// Accounts for the frameset start tag at `at`.
        fn start(&mut self, bytes: &[u8], at: usize) -> Result<(), String> {
            let Some(tags) = &self.tags else {
                self.tags = Some(frameset_tags(bytes, at)?);
                return Ok(());
            };
            if tags.binary_search(&at).is_ok() {
                return Ok(());
            }
            // The parser may have ignored the first tag and take effect here,
            // reading what follows differently: only a plain count is safe.
            if !self.counted_literally {
                let literal = (0..bytes.len())
                    .filter(|&at| bytes[at] == b'<' && starts_tag(&bytes[at..], b"<", b"frameset"));
                if literal.count() > MAX_FRAMESETS {
                    return Err(too_deep());
                }
                self.counted_literally = true;
            }
            // That other reading may also turn raw text into tags.
            self.readings += 1;
            if self.readings > MAX_FRAMESET_READINGS {
                return Err(too_deep());
            }
            self.tags = Some(frameset_tags(bytes, at)?);
            Ok(())
        }
    }

    /// The frameset start tags from `at` on, read as inside a frameset.
    ///
    /// There only `<noframes>` holds raw text. Scripts and other text-only
    /// elements are ignored, which makes their content markup.
    fn frameset_tags(bytes: &[u8], mut at: usize) -> Result<Vec<usize>, String> {
        let mut tags = Vec::new();
        let mut roots = RootAttributes::default();
        while let Some(found) = find_byte(bytes, b'<', at) {
            let rest = &bytes[found..];
            let Some(&next) = rest.get(1) else { break };
            at = if rest.starts_with(b"<!--") {
                comment_end(bytes, found + 4)
            } else if next.is_ascii_alphabetic() {
                let Some((tag, end)) = Tag::read(bytes, found + 1)? else {
                    break;
                };
                roots.add(&tag)?;
                if tag.name.eq_ignore_ascii_case(b"frameset") {
                    if tags.len() >= MAX_FRAMESETS {
                        return Err(too_deep());
                    }
                    tags.push(found);
                }
                if tag.name.eq_ignore_ascii_case(b"noframes") {
                    raw_text_end(bytes, end, tag.name)?
                } else {
                    end
                }
            } else if next == b'/' && rest.get(2).is_some_and(u8::is_ascii_alphabetic) {
                let Some((_, end)) = Tag::read(bytes, found + 2)? else {
                    break;
                };
                end
            } else if matches!(next, b'!' | b'?' | b'/') {
                find_byte(bytes, b'>', found + 2).map_or(bytes.len(), |end| end + 1)
            } else {
                found + 1
            };
        }
        Ok(tags)
    }

    fn find_byte(bytes: &[u8], wanted: u8, from: usize) -> Option<usize> {
        let rest = bytes.get(from..)?;
        Some(from + rest.iter().position(|&byte| byte == wanted)?)
    }

    fn find(bytes: &[u8], wanted: &[u8], mut from: usize) -> Option<usize> {
        loop {
            from = find_byte(bytes, wanted[0], from)?;
            if bytes[from..].starts_with(wanted) {
                return Some(from);
            }
            from += 1;
        }
    }

    /// Where a comment whose content starts at `from` ends.
    fn comment_end(bytes: &[u8], from: usize) -> usize {
        let rest = &bytes[from..];
        if rest.starts_with(b">") {
            return from + 1;
        }
        if rest.starts_with(b"->") {
            return from + 2;
        }
        let mut at = from;
        while let Some(found) = find(bytes, b"--", at) {
            let rest = &bytes[found + 2..];
            if rest.starts_with(b">") {
                return found + 3;
            }
            if rest.starts_with(b"!>") {
                return found + 4;
            }
            at = found + 1;
        }
        bytes.len()
    }

    /// Whether `bytes` starts with `prefix`, the tag name and a name delimiter.
    fn starts_tag(bytes: &[u8], prefix: &[u8], name: &[u8]) -> bool {
        let end = prefix.len() + name.len();
        bytes.len() > end
            && bytes.starts_with(prefix)
            && bytes[prefix.len()..end].eq_ignore_ascii_case(name)
            && (bytes[end].is_ascii_whitespace() || matches!(bytes[end], b'/' | b'>'))
    }

    /// Where the text-only element `name` ends, past its end tag.
    fn raw_text_end(bytes: &[u8], from: usize, name: &[u8]) -> Result<usize, String> {
        let script = name.eq_ignore_ascii_case(b"script");
        // A `<script>` inside `<!--` in a script hides the next `</script>`.
        let (mut escaped, mut hidden) = (false, false);
        let mut at = from;
        while let Some(&byte) = bytes.get(at) {
            let rest = &bytes[at..];
            if byte == b'<' {
                if script && !escaped && rest.starts_with(b"<!--") {
                    escaped = true;
                    // The dashes may also be those of `-->`, as in `<!-->`.
                    at += 2;
                    continue;
                }
                if starts_tag(rest, b"</", name) {
                    if !hidden {
                        let tag = Tag::read(bytes, at + 2)?;
                        return Ok(tag.map_or(bytes.len(), |(_, end)| end));
                    }
                    hidden = false;
                } else if escaped && starts_tag(rest, b"<", name) {
                    hidden = true;
                }
            } else if escaped && rest.starts_with(b"-->") {
                (escaped, hidden) = (false, false);
            }
            at += 1;
        }
        Ok(bytes.len())
    }

    /// One tag as the tokenizer sees it.
    struct Tag<'a> {
        name: &'a [u8],
        attributes: &'a [u8],
        attribute_count: usize,
        self_closing: bool,
        /// Has a `color`, `face` or `size` attribute, which makes `<font>` HTML.
        styles_font: bool,
    }

    impl<'a> Tag<'a> {
        /// Reads the tag whose name starts at `start`, up to past its `>`.
        ///
        /// Fails on too many attributes even when the tag never ends.
        fn read(bytes: &'a [u8], start: usize) -> Result<Option<(Self, usize)>, String> {
            let mut count = 0;
            let tag = Self::scan(bytes, start, &mut count);
            if count > MAX_TAG_ATTRIBUTES {
                return Err(too_many_attributes());
            }
            Ok(tag)
        }

        fn scan(bytes: &'a [u8], start: usize, count: &mut usize) -> Option<(Self, usize)> {
            let length_of = |from: usize, stop: fn(u8) -> bool| {
                let rest = &bytes[from..];
                rest.iter().position(|&byte| stop(byte))
            };
            let name_end = start
                + length_of(start, |b| {
                    b.is_ascii_whitespace() || matches!(b, b'/' | b'>')
                })?;
            let mut tag = Tag {
                name: &bytes[start..name_end],
                attributes: &[],
                attribute_count: 0,
                self_closing: false,
                styles_font: false,
            };
            let mut at = name_end;
            loop {
                at += length_of(at, |b| !b.is_ascii_whitespace())?;
                match bytes[at] {
                    b'>' => {
                        tag.attributes = &bytes[name_end..at];
                        tag.attribute_count = *count;
                        return Some((tag, at + 1));
                    }
                    b'/' => {
                        at += 1;
                        tag.self_closing = bytes.get(at) == Some(&b'>');
                        continue;
                    }
                    _ => {}
                }
                *count += 1;
                if *count > MAX_TAG_ATTRIBUTES {
                    return None;
                }
                // A leading `=` belongs to the attribute name.
                let end = at
                    + 1
                    + length_of(at + 1, |b| {
                        b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'=')
                    })?;
                let name = &bytes[at..end];
                tag.styles_font |= [&b"color"[..], b"face", b"size"]
                    .iter()
                    .any(|known| name.eq_ignore_ascii_case(known));
                at = end + length_of(end, |b| !b.is_ascii_whitespace())?;
                if bytes[at] != b'=' {
                    continue;
                }
                at += 1;
                at += length_of(at, |b| !b.is_ascii_whitespace())?;
                at = match bytes[at] {
                    quote @ (b'"' | b'\'') => find_byte(bytes, quote, at + 1)? + 1,
                    _ => at + length_of(at, |b| b.is_ascii_whitespace() || b == b'>')?,
                };
            }
        }
    }

    /// Counts the attributes merged into the document's root elements.
    #[derive(Default)]
    struct RootAttributes(usize);

    impl RootAttributes {
        fn add(&mut self, tag: &Tag<'_>) -> Result<(), String> {
            let is_root = [&b"html"[..], b"body"]
                .iter()
                .any(|name| tag.name.eq_ignore_ascii_case(name));
            if is_root {
                self.0 += tag.attribute_count;
                if self.0 > MAX_ROOT_ATTRIBUTES {
                    return Err(too_many_attributes());
                }
            }
            Ok(())
        }
    }

    /// How the tokenizer reads what follows a start tag.
    enum Content {
        Markup,
        Raw,
        Plaintext,
    }

    /// How an element behaves on the parser's stack of open elements.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Other,
        Block,
        P,
        Li,
        /// `dd` or `dt`.
        Definition,
        Heading,
        Formatting,
        Button,
        Form,
        Object,
        Select,
        Option,
        Optgroup,
        Ruby,
        /// `rb`, `rp`, `rt` or `rtc`.
        RubyText,
        Table,
        Caption,
        /// `tbody`, `thead`, `tfoot` or `colgroup`.
        Section,
        Row,
        Cell,
        Template,
        Svg,
        Math,
        Void,
        Raw,
        Plaintext,
        Ignored,
    }

    /// Longest name [`Kind::of`] knows; longer ones are ordinary elements.
    const LONGEST_KNOWN_NAME: usize = 10;

    impl Kind {
        fn of(name: &[u8]) -> Self {
            let mut lower = [0; LONGEST_KNOWN_NAME];
            let Some(lower) = lower.get_mut(..name.len()) else {
                return Self::Other;
            };
            lower.copy_from_slice(name);
            lower.make_ascii_lowercase();
            match &*lower {
                b"address" | b"article" | b"aside" | b"blockquote" | b"center" | b"details"
                | b"dialog" | b"dir" | b"div" | b"dl" | b"fieldset" | b"figcaption" | b"figure"
                | b"footer" | b"header" | b"hgroup" | b"listing" | b"main" | b"menu" | b"nav"
                | b"ol" | b"pre" | b"search" | b"section" | b"summary" | b"ul" => Self::Block,
                b"p" => Self::P,
                b"li" => Self::Li,
                b"dd" | b"dt" => Self::Definition,
                b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" => Self::Heading,
                b"a" | b"b" | b"big" | b"code" | b"em" | b"font" | b"i" | b"nobr" | b"s"
                | b"small" | b"strike" | b"strong" | b"tt" | b"u" => Self::Formatting,
                b"button" => Self::Button,
                b"form" => Self::Form,
                b"applet" | b"marquee" | b"object" => Self::Object,
                b"select" => Self::Select,
                b"option" => Self::Option,
                b"optgroup" => Self::Optgroup,
                b"ruby" => Self::Ruby,
                b"rb" | b"rp" | b"rt" | b"rtc" => Self::RubyText,
                b"table" => Self::Table,
                b"caption" => Self::Caption,
                b"tbody" | b"thead" | b"tfoot" | b"colgroup" => Self::Section,
                b"tr" => Self::Row,
                b"td" | b"th" => Self::Cell,
                b"template" => Self::Template,
                b"svg" => Self::Svg,
                b"math" => Self::Math,
                b"area" | b"base" | b"basefont" | b"bgsound" | b"br" | b"embed" | b"hr"
                | b"image" | b"img" | b"input" | b"keygen" | b"link" | b"meta" | b"param"
                | b"source" | b"track" | b"wbr" => Self::Void,
                b"iframe" | b"noembed" | b"noframes" | b"noscript" | b"script" | b"style"
                | b"textarea" | b"title" | b"xmp" => Self::Raw,
                b"plaintext" => Self::Plaintext,
                b"body" | b"col" | b"frame" | b"frameset" | b"head" | b"html" => Self::Ignored,
                _ => Self::Other,
            }
        }

        /// Closed implicitly by a block that ends around it.
        fn is_implied_end(self) -> bool {
            matches!(
                self,
                Self::P
                    | Self::Li
                    | Self::Definition
                    | Self::Option
                    | Self::Optgroup
                    | Self::RubyText
            )
        }

        fn is_table_part(self) -> bool {
            matches!(self, Self::Caption | Self::Section | Self::Row | Self::Cell)
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Namespace {
        Html,
        Svg,
        Math,
    }

    #[derive(Clone, Copy)]
    struct OpenElement<'a> {
        name: &'a [u8],
        kind: Kind,
        namespace: Namespace,
        id: u32,
    }

    impl OpenElement<'_> {
        fn is_html(&self) -> bool {
            self.namespace == Namespace::Html
        }

        /// Foreign elements whose children are parsed as HTML again.
        fn is_integration_point(&self) -> bool {
            let named = |names: &[&[u8]]| {
                names
                    .iter()
                    .any(|name| self.name.eq_ignore_ascii_case(name))
            };
            match self.namespace {
                Namespace::Html => false,
                Namespace::Svg => named(&[b"foreignobject", b"desc", b"title"]),
                Namespace::Math => named(&[b"mi", b"mo", b"mn", b"ms", b"mtext"]),
            }
        }

        fn is(&self, kind: Kind) -> bool {
            self.is_html() && self.kind == kind
        }

        /// Ends the search for an element to close.
        fn is_scope(&self) -> bool {
            self.is_integration_point()
                || self.is_html()
                    && matches!(
                        self.kind,
                        Kind::Caption
                            | Kind::Table
                            | Kind::Cell
                            | Kind::Object
                            | Kind::Select
                            | Kind::Template
                    )
        }

        fn is_special(&self) -> bool {
            self.is_html()
                && match self.kind {
                    Kind::Other
                    | Kind::Formatting
                    | Kind::Option
                    | Kind::Optgroup
                    | Kind::Ruby
                    | Kind::RubyText => false,
                    Kind::Block => ![&b"dialog"[..], b"search"]
                        .iter()
                        .any(|name| self.name.eq_ignore_ascii_case(name)),
                    _ => true,
                }
        }
    }

    /// A formatting element that is reopened until its own end tag closes it.
    #[derive(Clone, Copy)]
    struct ActiveFormat<'a> {
        element: OpenElement<'a>,
        attributes: &'a [u8],
        open: bool,
    }

    /// What table tags do inside the innermost table or template.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TableMode {
        Table,
        Body,
        Row,
        Cell,
        Caption,
        /// A template whose first child has yet to decide the mode.
        Undecided,
        /// A template of ordinary content, where table parts are ignored.
        Flow,
        /// A template of `<col>`s, where everything else is ignored.
        Columns,
    }

    /// The stack of open elements the HTML parser would hold.
    ///
    /// Follows the tree-construction rules, since optional end tags are legal and
    /// misnested ones are common: counting tags would refuse ordinary pages, and
    /// closing more than the parser does would let hostile ones through.
    #[derive(Default)]
    struct OpenElements<'a> {
        stack: Vec<OpenElement<'a>>,
        /// Entries are separated by `None` markers where an element such as a
        /// table cell isolates its formatting.
        formats: Vec<Option<ActiveFormat<'a>>>,
        /// One mode for each open table and template.
        modes: Vec<TableMode>,
        /// The form that a new `<form>` may not nest in.
        form: Option<u32>,
        next_id: u32,
        reopened: usize,
    }

    impl<'a> OpenElements<'a> {
        fn in_foreign_element(&self) -> bool {
            self.stack.last().is_some_and(|element| !element.is_html())
        }

        fn push(
            &mut self,
            name: &'a [u8],
            kind: Kind,
            namespace: Namespace,
        ) -> Result<u32, String> {
            // `html` and `body` are always open and not on this stack.
            if self.stack.len() + 2 >= MAX_HTML_DEPTH {
                return Err(too_deep());
            }
            self.next_id = self.next_id.wrapping_add(1);
            self.stack.push(OpenElement {
                name,
                kind,
                namespace,
                id: self.next_id,
            });
            Ok(self.next_id)
        }

        fn pop(&mut self) {
            let Some(element) = self.stack.pop() else {
                return;
            };
            if element.is(Kind::Table) || element.is(Kind::Template) {
                self.modes.pop();
            }
            if element.is(Kind::Formatting)
                && let Some(index) = self.format_index(element.id)
                && let Some(format) = &mut self.formats[index]
            {
                format.open = false;
            }
        }

        fn truncate(&mut self, length: usize) {
            while self.stack.len() > length {
                self.pop();
            }
        }

        fn format_index(&self, id: u32) -> Option<usize> {
            self.formats
                .iter()
                .rposition(|entry| entry.is_some_and(|format| format.element.id == id))
        }

        /// The innermost match that no scope boundary or `barrier` hides.
        fn in_scope(
            &self,
            matches: impl Fn(&OpenElement<'a>) -> bool,
            barrier: impl Fn(&OpenElement<'a>) -> bool,
        ) -> Option<usize> {
            for (index, element) in self.stack.iter().enumerate().rev() {
                if element.is_html() && matches(element) {
                    return Some(index);
                }
                if element.is_scope() || barrier(element) {
                    return None;
                }
            }
            None
        }

        fn close_in_scope(&mut self, matches: impl Fn(&OpenElement<'a>) -> bool) -> bool {
            let found = self.in_scope(matches, |_| false);
            if let Some(index) = found {
                self.truncate(index);
            }
            found.is_some()
        }

        fn close_p(&mut self) {
            let found = self.in_scope(|e| e.kind == Kind::P, |e| e.is(Kind::Button));
            if let Some(index) = found {
                self.truncate(index);
            }
        }

        fn close_implied(&mut self, except: &[Kind]) {
            while let Some(element) = self.stack.last()
                && element.is_html()
                && element.kind.is_implied_end()
                && !except.contains(&element.kind)
            {
                self.pop();
            }
        }

        fn clear_formats_to_marker(&mut self) {
            while let Some(Some(_)) = self.formats.pop() {}
        }

        fn text(&mut self, text: &[u8]) -> Result<(), String> {
            if text.is_empty() {
                return Ok(());
            }
            // Whitespace between table parts stays in the table.
            let in_table = self
                .stack
                .last()
                .is_some_and(|e| e.is(Kind::Table) || e.is(Kind::Section) || e.is(Kind::Row));
            if in_table && text.iter().all(u8::is_ascii_whitespace) {
                return Ok(());
            }
            if self
                .stack
                .last()
                .is_some_and(|e| !e.is_html() && !e.is_integration_point())
            {
                return Ok(());
            }
            self.reopen_formats()
        }

        /// Reopens the formatting elements that a closed block took with it.
        fn reopen_formats(&mut self) -> Result<(), String> {
            let first = self
                .formats
                .iter()
                .rposition(|entry| entry.is_none_or(|format| format.open))
                .map_or(0, |index| index + 1);
            for index in first..self.formats.len() {
                let Some(format) = self.formats[index] else {
                    continue;
                };
                self.reopened += 1;
                if self.reopened > MAX_REOPENED_ELEMENTS {
                    return Err(
                        "the page could not be read: too much unclosed formatting".to_string()
                    );
                }
                let element = format.element;
                let id = self.push(element.name, element.kind, element.namespace)?;
                self.formats[index] = Some(ActiveFormat {
                    element: OpenElement { id, ..element },
                    open: true,
                    ..format
                });
            }
            Ok(())
        }

        fn in_template(&self) -> bool {
            self.stack.iter().any(|element| element.is(Kind::Template))
        }

        /// Whether the position is inside a table but in none of its cells.
        fn between_cells(&self) -> bool {
            matches!(
                self.modes.last(),
                Some(TableMode::Table | TableMode::Body | TableMode::Row)
            )
        }

        fn start(&mut self, tag: &Tag<'a>) -> Result<Content, String> {
            let kind = Kind::of(tag.name);
            if let Some(&current) = self.stack.last()
                && !current.is_html()
                && !self.reads_as_html(&current, tag, kind)
            {
                if !breaks_out_of_foreign(tag) {
                    if !tag.self_closing {
                        self.push(tag.name, kind, current.namespace)?;
                    }
                    return Ok(Content::Markup);
                }
                while let Some(element) = self.stack.last()
                    && !element.is_html()
                    && !element.is_integration_point()
                {
                    self.pop();
                }
            }
            self.start_html(tag, kind)
        }

        /// Whether a start tag directly inside the foreign `current` is HTML.
        fn reads_as_html(&self, current: &OpenElement<'a>, tag: &Tag<'a>, kind: Kind) -> bool {
            let named = |name: &[u8]| tag.name.eq_ignore_ascii_case(name);
            if current.namespace == Namespace::Math {
                if current.name.eq_ignore_ascii_case(b"annotation-xml") {
                    return kind == Kind::Svg;
                }
                if named(b"mglyph") || named(b"malignmark") {
                    return false;
                }
            }
            current.is_integration_point()
        }

        fn start_html(&mut self, tag: &Tag<'a>, kind: Kind) -> Result<Content, String> {
            let html = Namespace::Html;
            if self.stack.last().is_some_and(|e| e.is(Kind::Template))
                && kind != Kind::Template
                && let Some(mode) = self.modes.last_mut()
            {
                if *mode == TableMode::Undecided {
                    if tag.name.eq_ignore_ascii_case(b"col") {
                        *mode = TableMode::Columns;
                    } else if !kind.is_table_part() && !is_head_content(tag.name) {
                        *mode = TableMode::Flow;
                    }
                }
                if *mode == TableMode::Columns {
                    return Ok(Content::Markup);
                }
            }
            match kind {
                Kind::Ignored => {
                    if tag.name.eq_ignore_ascii_case(b"col") {
                        self.table_part(b"colgroup", Kind::Section, true)?;
                        if self.stack.last().is_some_and(is_colgroup) {
                            self.pop();
                        }
                    }
                    return Ok(Content::Markup);
                }
                Kind::Plaintext => return Ok(Content::Plaintext),
                Kind::Raw => {
                    if tag.name.eq_ignore_ascii_case(b"xmp") {
                        self.close_p();
                        self.reopen_formats()?;
                    }
                    return Ok(Content::Raw);
                }
                Kind::Void => {
                    self.start_void(tag)?;
                    return Ok(Content::Markup);
                }
                Kind::Caption | Kind::Section | Kind::Row | Kind::Cell => {
                    self.table_part(tag.name, kind, true)?;
                    return Ok(Content::Markup);
                }
                Kind::Table => {
                    while self.between_cells() {
                        let Some(table) = self.table_index() else {
                            break;
                        };
                        if self.stack[table].is(Kind::Template) {
                            return Ok(Content::Markup);
                        }
                        self.truncate(table);
                    }
                }
                Kind::Template => {
                    self.formats.push(None);
                }
                Kind::Block => self.close_p(),
                Kind::P => self.close_p(),
                Kind::Li | Kind::Definition => {
                    let mut found = None;
                    for (index, element) in self.stack.iter().enumerate().rev() {
                        if element.is(kind) {
                            found = Some(index);
                            break;
                        }
                        let transparent = element.kind == Kind::P
                            || [&b"address"[..], b"div"]
                                .iter()
                                .any(|name| element.name.eq_ignore_ascii_case(name));
                        if element.is_special() && !transparent {
                            break;
                        }
                    }
                    if let Some(index) = found {
                        self.truncate(index);
                    }
                    self.close_p();
                }
                Kind::Heading => {
                    self.close_p();
                    if self.stack.last().is_some_and(|e| e.is(Kind::Heading)) {
                        self.pop();
                    }
                }
                Kind::Form => return self.start_form(tag),
                Kind::Button => {
                    self.close_in_scope(|e| e.kind == Kind::Button);
                    self.reopen_formats()?;
                }
                Kind::Formatting => {
                    self.start_format(tag)?;
                    return Ok(Content::Markup);
                }
                Kind::Object => {
                    self.reopen_formats()?;
                    self.formats.push(None);
                }
                Kind::Select => {
                    if self.close_in_scope(|e| e.kind == Kind::Select) {
                        return Ok(Content::Markup);
                    }
                    self.reopen_formats()?;
                }
                Kind::Option | Kind::Optgroup => {
                    if self
                        .in_scope(|e| e.kind == Kind::Select, |_| false)
                        .is_some()
                    {
                        let except: &[Kind] = match kind {
                            Kind::Option => &[Kind::Optgroup],
                            _ => &[],
                        };
                        self.close_implied(except);
                    } else if self.stack.last().is_some_and(|e| e.is(Kind::Option)) {
                        self.pop();
                    }
                    self.reopen_formats()?;
                }
                Kind::RubyText => {
                    if self.in_scope(|e| e.kind == Kind::Ruby, |_| false).is_some() {
                        self.close_implied(&[]);
                    }
                }
                Kind::Svg | Kind::Math => {
                    self.reopen_formats()?;
                    if !tag.self_closing {
                        let namespace = match kind {
                            Kind::Svg => Namespace::Svg,
                            _ => Namespace::Math,
                        };
                        self.push(tag.name, kind, namespace)?;
                    }
                    return Ok(Content::Markup);
                }
                Kind::Ruby | Kind::Other => self.reopen_formats()?,
            }
            self.push(tag.name, kind, html)?;
            match kind {
                Kind::Table => self.modes.push(TableMode::Table),
                Kind::Template => self.modes.push(TableMode::Undecided),
                _ => {}
            }
            Ok(Content::Markup)
        }

        fn start_void(&mut self, tag: &Tag<'a>) -> Result<(), String> {
            let named =
                |names: &[&[u8]]| names.iter().any(|name| tag.name.eq_ignore_ascii_case(name));
            if named(&[b"hr"]) {
                self.close_p();
                if self
                    .in_scope(|e| e.kind == Kind::Select, |_| false)
                    .is_some()
                {
                    self.close_implied(&[]);
                }
            } else if named(&[b"input"]) {
                self.close_in_scope(|e| e.kind == Kind::Select);
                self.reopen_formats()?;
            } else if named(&[
                b"area", b"br", b"embed", b"image", b"img", b"keygen", b"wbr",
            ]) {
                self.reopen_formats()?;
            }
            Ok(())
        }

        fn start_form(&mut self, tag: &Tag<'a>) -> Result<Content, String> {
            let in_template = self.in_template();
            if !in_template && self.form.is_some() {
                return Ok(Content::Markup);
            }
            if self.between_cells() {
                // Opened and closed at once; its end tag finds nothing open.
                if !in_template {
                    self.form = Some(0);
                }
                return Ok(Content::Markup);
            }
            self.close_p();
            let id = self.push(tag.name, Kind::Form, Namespace::Html)?;
            if !in_template {
                self.form = Some(id);
            }
            Ok(Content::Markup)
        }

        /// The innermost table or template.
        fn table_index(&self) -> Option<usize> {
            self.stack
                .iter()
                .rposition(|e| e.is(Kind::Table) || e.is(Kind::Template))
        }

        /// Processes the start or end tag of a table part, or a `</table>`.
        ///
        /// Like the parser, closes one enclosing part after another until a
        /// mode takes or ignores the tag.
        fn table_part(&mut self, name: &'a [u8], kind: Kind, start: bool) -> Result<(), String> {
            let Some(base) = self.table_index() else {
                return Ok(());
            };
            let in_table = self.stack[base].is(Kind::Table);
            let end_of = |wanted: Kind| !start && kind == wanted;
            loop {
                let above = |matches: &dyn Fn(&OpenElement<'a>) -> bool| {
                    let found = self.stack[base + 1..]
                        .iter()
                        .rposition(|e| e.is_html() && matches(e));
                    found.map(|offset| base + 1 + offset)
                };
                let named = above(&|e| e.name.eq_ignore_ascii_case(name)).is_some();
                let row = above(&|e| e.kind == Kind::Row);
                let section = above(&|e| e.kind == Kind::Section && !is_colgroup(e));
                let mode = self.modes.last_mut();
                let mode = mode.expect("one mode per open table and template");
                match *mode {
                    TableMode::Flow | TableMode::Columns => return Ok(()),
                    TableMode::Undecided if !start => return Ok(()),
                    TableMode::Undecided => {
                        *mode = match kind {
                            Kind::Row => TableMode::Body,
                            Kind::Cell => TableMode::Row,
                            _ => TableMode::Table,
                        };
                    }
                    TableMode::Cell => {
                        let closes = match kind {
                            _ if start => true,
                            Kind::Table => in_table,
                            Kind::Caption => false,
                            _ => named && !name.eq_ignore_ascii_case(b"colgroup"),
                        };
                        let ends_cell = end_of(Kind::Cell);
                        let cell = above(&|e| {
                            e.kind == Kind::Cell
                                && (!ends_cell || e.name.eq_ignore_ascii_case(name))
                        });
                        let Some(cell) = cell.filter(|_| closes) else {
                            return Ok(());
                        };
                        *mode = TableMode::Row;
                        self.truncate(cell);
                        self.clear_formats_to_marker();
                        if ends_cell {
                            return Ok(());
                        }
                    }
                    TableMode::Caption => {
                        let closes = start || matches!(kind, Kind::Caption | Kind::Table);
                        let caption = above(&|e| e.kind == Kind::Caption);
                        let Some(caption) = caption.filter(|_| closes) else {
                            return Ok(());
                        };
                        *mode = TableMode::Table;
                        self.truncate(caption);
                        self.clear_formats_to_marker();
                        if end_of(Kind::Caption) {
                            return Ok(());
                        }
                    }
                    TableMode::Row => {
                        if start && kind == Kind::Cell {
                            *mode = TableMode::Cell;
                            self.truncate(row.unwrap_or(base) + 1);
                            self.formats.push(None);
                            self.push(name, kind, Namespace::Html)?;
                            return Ok(());
                        }
                        let closes = match kind {
                            _ if start => true,
                            Kind::Row | Kind::Table => true,
                            Kind::Section => named && !name.eq_ignore_ascii_case(b"colgroup"),
                            _ => false,
                        };
                        let Some(row) = row.filter(|_| closes) else {
                            return Ok(());
                        };
                        *mode = TableMode::Body;
                        self.truncate(row);
                        if end_of(Kind::Row) {
                            return Ok(());
                        }
                    }
                    TableMode::Body => {
                        if start && matches!(kind, Kind::Row | Kind::Cell) {
                            *mode = TableMode::Row;
                            self.truncate(section.unwrap_or(base) + 1);
                            if kind == Kind::Row {
                                self.push(name, kind, Namespace::Html)?;
                                return Ok(());
                            }
                            self.push(b"tr", Kind::Row, Namespace::Html)?;
                            continue;
                        }
                        let ends_section = end_of(Kind::Section);
                        let closes = if ends_section {
                            named && !name.eq_ignore_ascii_case(b"colgroup")
                        } else {
                            // The parser forgets `<thead>` in this check.
                            let body = above(&|e| {
                                e.kind == Kind::Section && !e.name.eq_ignore_ascii_case(b"thead")
                            });
                            (start || kind == Kind::Table) && (in_table || body.is_some())
                        };
                        if !closes {
                            return Ok(());
                        }
                        *mode = TableMode::Table;
                        if let Some(section) = section {
                            self.truncate(section);
                        }
                        if ends_section {
                            return Ok(());
                        }
                    }
                    TableMode::Table if !start => {
                        if kind == Kind::Table && in_table {
                            self.truncate(base);
                        } else if name.eq_ignore_ascii_case(b"colgroup")
                            && self.stack.last().is_some_and(is_colgroup)
                        {
                            self.pop();
                        }
                        return Ok(());
                    }
                    TableMode::Table => {
                        let next = match kind {
                            Kind::Caption => TableMode::Caption,
                            Kind::Section if name.eq_ignore_ascii_case(b"colgroup") => {
                                TableMode::Table
                            }
                            _ => TableMode::Body,
                        };
                        *mode = next;
                        self.truncate(base + 1);
                        if matches!(kind, Kind::Row | Kind::Cell) {
                            self.push(b"tbody", Kind::Section, Namespace::Html)?;
                            continue;
                        }
                        if kind == Kind::Caption {
                            self.formats.push(None);
                        }
                        self.push(name, kind, Namespace::Html)?;
                        return Ok(());
                    }
                }
            }
        }

        fn start_format(&mut self, tag: &Tag<'a>) -> Result<(), String> {
            let named =
                |element: &OpenElement<'a>, name: &[u8]| element.name.eq_ignore_ascii_case(name);
            if tag.name.eq_ignore_ascii_case(b"a") {
                let previous = self
                    .active_formats()
                    .find(|(_, format)| named(&format.element, b"a"))
                    .map(|(_, format)| format.element.id);
                if let Some(id) = previous {
                    self.close_format(b"a");
                    if let Some(index) = self.format_index(id) {
                        self.formats.remove(index);
                    }
                    if let Some(index) = self.stack.iter().rposition(|e| e.id == id) {
                        self.stack.remove(index);
                    }
                }
            }
            self.reopen_formats()?;
            if tag.name.eq_ignore_ascii_case(b"nobr")
                && self.in_scope(|e| named(e, b"nobr"), |_| false).is_some()
            {
                self.close_format(b"nobr");
                self.reopen_formats()?;
            }
            // Only the last three identical elements are ever reopened.
            let oldest = self
                .active_formats()
                .filter(|(_, format)| {
                    named(&format.element, tag.name) && format.attributes == tag.attributes
                })
                .map(|(index, _)| index)
                .nth(2);
            if let Some(oldest) = oldest {
                self.formats.remove(oldest);
            }
            let id = self.push(tag.name, Kind::Formatting, Namespace::Html)?;
            self.formats.push(Some(ActiveFormat {
                element: OpenElement {
                    name: tag.name,
                    kind: Kind::Formatting,
                    namespace: Namespace::Html,
                    id,
                },
                attributes: tag.attributes,
                open: true,
            }));
            Ok(())
        }

        /// The formatting entries after the last marker, newest first.
        fn active_formats(&self) -> impl Iterator<Item = (usize, &ActiveFormat<'a>)> {
            self.formats
                .iter()
                .enumerate()
                .rev()
                .map_while(|(index, entry)| Some((index, entry.as_ref()?)))
        }

        /// The parser's "adoption agency" for a formatting end tag.
        fn close_format(&mut self, name: &[u8]) {
            if let Some(current) = self.stack.last()
                && current.is_html()
                && current.name.eq_ignore_ascii_case(name)
                && self.format_index(current.id).is_none()
            {
                self.pop();
                return;
            }
            for _ in 0..8 {
                let found = self
                    .active_formats()
                    .find(|(_, format)| format.element.name.eq_ignore_ascii_case(name))
                    .map(|(index, format)| (index, format.element));
                let Some((entry, element)) = found else {
                    self.close_generic(name);
                    return;
                };
                let Some(index) = self.stack.iter().rposition(|e| e.id == element.id) else {
                    self.formats.remove(entry);
                    return;
                };
                if self.stack[index + 1..].iter().any(OpenElement::is_scope) {
                    return;
                }
                let block = self.stack[index..].iter().position(OpenElement::is_special);
                let Some(block) = block.map(|offset| index + offset) else {
                    self.truncate(index);
                    self.formats.remove(entry);
                    return;
                };
                // The block moves out of the element, which continues inside it.
                let moved = self.stack.remove(index);
                self.stack.insert(block, moved);
                let mut kept = 0;
                for between in (index..block - 1).rev() {
                    let id = self.stack[between].id;
                    let active = self.format_index(id);
                    kept += 1;
                    if let Some(active) = active
                        && kept > 3
                    {
                        self.formats.remove(active);
                    }
                    if active.is_none() || kept > 3 {
                        self.stack.remove(between);
                    }
                }
            }
        }

        /// Closes an element that no rule names, unless a block is in between.
        fn close_generic(&mut self, name: &[u8]) {
            for index in (0..self.stack.len()).rev() {
                let element = &self.stack[index];
                if element.is_html() && element.name.eq_ignore_ascii_case(name) {
                    self.truncate(index);
                    return;
                }
                if element.is_special() {
                    return;
                }
            }
        }

        fn end(&mut self, tag: &Tag<'a>) -> Result<(), String> {
            let name = tag.name;
            let kind = Kind::of(name);
            if self.in_foreign_element() {
                if kind == Kind::P || name.eq_ignore_ascii_case(b"br") {
                    while let Some(element) = self.stack.last()
                        && !element.is_html()
                        && !element.is_integration_point()
                    {
                        self.pop();
                    }
                } else {
                    for index in (0..self.stack.len()).rev() {
                        let element = &self.stack[index];
                        if element.is_html() {
                            break;
                        }
                        if element.name.eq_ignore_ascii_case(name) {
                            self.truncate(index);
                            return Ok(());
                        }
                    }
                }
            }
            let same_name = |e: &OpenElement<'a>| e.name.eq_ignore_ascii_case(name);
            match kind {
                Kind::P => self.close_p(),
                Kind::Li => {
                    let list = |e: &OpenElement<'a>| {
                        e.is_html()
                            && [&b"ol"[..], b"ul"]
                                .iter()
                                .any(|n| e.name.eq_ignore_ascii_case(n))
                    };
                    if let Some(index) = self.in_scope(|e| e.kind == Kind::Li, list) {
                        self.truncate(index);
                    }
                }
                Kind::Heading => {
                    self.close_in_scope(|e| e.kind == Kind::Heading);
                }
                Kind::Block | Kind::Definition | Kind::Button | Kind::Select => {
                    self.close_in_scope(same_name);
                }
                Kind::Object => {
                    if self.close_in_scope(same_name) {
                        self.clear_formats_to_marker();
                    }
                }
                Kind::Form => self.end_form(),
                Kind::Formatting => self.close_format(name),
                Kind::Template => {
                    if let Some(index) = self.stack.iter().rposition(|e| e.is(Kind::Template)) {
                        self.truncate(index);
                        self.clear_formats_to_marker();
                    }
                }
                Kind::Table | Kind::Caption | Kind::Section | Kind::Row | Kind::Cell => {
                    self.table_part(name, kind, false)?;
                }
                Kind::Void => {
                    if name.eq_ignore_ascii_case(b"br") {
                        self.reopen_formats()?;
                    }
                }
                Kind::Ignored | Kind::Raw | Kind::Plaintext => {}
                Kind::Other
                | Kind::Option
                | Kind::Optgroup
                | Kind::Ruby
                | Kind::RubyText
                | Kind::Svg
                | Kind::Math => self.close_generic(name),
            }
            Ok(())
        }

        fn end_form(&mut self) {
            if self.in_template() {
                self.close_in_scope(|e| e.kind == Kind::Form);
                return;
            }
            let Some(id) = self.form.take() else {
                return;
            };
            // Only the form itself closes: what it contains stays open.
            if let Some(index) = self.in_scope(|e| e.id == id, |_| false) {
                self.close_implied(&[]);
                self.stack.remove(index);
            }
        }
    }

    fn is_colgroup(element: &OpenElement<'_>) -> bool {
        element.is(Kind::Section) && element.name.eq_ignore_ascii_case(b"colgroup")
    }

    /// Elements that may precede the first child that decides a template.
    fn is_head_content(name: &[u8]) -> bool {
        const NAMES: &[&[u8]] = &[
            b"base",
            b"basefont",
            b"bgsound",
            b"link",
            b"meta",
            b"noframes",
            b"script",
            b"style",
            b"title",
        ];
        NAMES.iter().any(|known| name.eq_ignore_ascii_case(known))
    }

    /// Whether the parser leaves SVG or MathML when it meets this start tag.
    fn breaks_out_of_foreign(tag: &Tag<'_>) -> bool {
        const NAMES: &[&[u8]] = &[
            b"b",
            b"big",
            b"blockquote",
            b"body",
            b"br",
            b"center",
            b"code",
            b"dd",
            b"div",
            b"dl",
            b"dt",
            b"em",
            b"embed",
            b"h1",
            b"h2",
            b"h3",
            b"h4",
            b"h5",
            b"h6",
            b"head",
            b"hr",
            b"i",
            b"img",
            b"li",
            b"listing",
            b"menu",
            b"meta",
            b"nobr",
            b"ol",
            b"p",
            b"pre",
            b"ruby",
            b"s",
            b"small",
            b"span",
            b"strong",
            b"strike",
            b"sub",
            b"sup",
            b"table",
            b"tt",
            b"u",
            b"ul",
            b"var",
        ];
        if tag.name.eq_ignore_ascii_case(b"font") {
            return tag.styles_font;
        }
        NAMES.iter().any(|name| tag.name.eq_ignore_ascii_case(name))
    }

    fn too_many_attributes() -> String {
        "the page could not be read: too many attributes on one element".to_string()
    }

    fn too_deep() -> String {
        format!("the page could not be read: elements nest deeper than {MAX_HTML_DEPTH} levels")
    }
}

/// The readable text of a parsed HTML document.
pub fn main_text(html: &Html) -> String {
    main_text_limited(html, MAX_CHARS)
}

/// The readable text of a parsed HTML document, capped at the given length.
///
/// The container is chosen before the cap applies, so a long article is not
/// lost to a shorter sibling that happens to come first in the document.
pub fn main_text_limited(html: &Html, max: usize) -> String {
    let text = largest_container(html)
        .or_else(|| body_text(html))
        .unwrap_or_default();
    truncate(&text, max)
}

/// The readable text of the largest article-like container that has any.
fn largest_container(html: &Html) -> Option<String> {
    main_container(html).map(readable_text)
}

/// A semantic container shorter than this is only a lead-in or caption-sized
/// fragment, so a substantially better density-scored container may replace it.
const MIN_SEMANTIC_CHARS: usize = 200;

/// The article-like container that holds the main content, chosen by the
/// amount of readable text like [`main_text_limited`] picks it.
pub(crate) fn main_container(html: &Html) -> Option<ElementRef<'_>> {
    let body = body_element(html)?;
    let mut semantic = None;
    let mut fallback = None;
    let mut body_score = 0;
    let mut walk = vec![Step::Enter(*body)];
    let mut frames: Vec<ReadabilityFrame<'_>> = Vec::new();
    while let Some(step) = walk.pop() {
        let node = match step {
            Step::Enter(node) => node,
            Step::Break => {
                let frame = frames.pop().expect("one frame per entered element");
                let depth = frames.len();
                if frame.semantic
                    && frame.text > 0
                    && semantic.is_none_or(|(_, score)| frame.text >= score)
                {
                    semantic = Some((frame.element, frame.text));
                }
                let score = frame.text.saturating_sub(frame.links);
                if frame.candidate && fallback.is_none_or(|(_, best)| (score, depth) > best) {
                    fallback = Some((frame.element, (score, depth)));
                }
                if let Some(parent) = frames.last_mut() {
                    parent.text += frame.text;
                    parent.links += frame.links;
                } else {
                    body_score = score;
                }
                continue;
            }
        };
        if let Some(text) = node.value().as_text() {
            if let Some(frame) = frames.last_mut() {
                let count = text.chars().filter(|ch| !ch.is_whitespace()).count();
                frame.text += count;
                if frame.in_link {
                    frame.links += count;
                }
            }
            continue;
        }
        let Some(element) = ElementRef::wrap(node) else {
            continue;
        };
        let value = element.value();
        let name = value.name();
        let parent = frames.last();
        let in_semantic = parent.is_some_and(|frame| frame.in_semantic);
        let around = parent.map_or_else(Surroundings::default, |frame| frame.inside);
        let semantic = is_semantic_container(value);
        if NON_CONTENT.contains(&name)
            || is_page_chrome(&element, around)
            || is_boilerplate(&element)
            || repeats_a_formula(&element)
        {
            continue;
        }
        frames.push(ReadabilityFrame {
            element,
            semantic,
            in_semantic: semantic || in_semantic,
            inside: around.inside(element),
            in_link: name == "a" || parent.is_some_and(|frame| frame.in_link),
            candidate: !in_semantic && !semantic && matches!(name, "section" | "div"),
            text: 0,
            links: 0,
        });
        walk.push(Step::Break);
        walk.extend(node.children().rev().map(Step::Enter));
    }

    let semantic_chars = semantic.map_or(0, |(_, score)| score);
    if semantic_chars < MIN_SEMANTIC_CHARS
        && let Some((candidate, (score, _))) = fallback
        && score >= 32
        && score >= body_score.div_ceil(2)
        && score > semantic_chars * 2
    {
        return Some(candidate);
    }
    semantic.map(|(element, _)| element)
}

struct ReadabilityFrame<'a> {
    element: ElementRef<'a>,
    semantic: bool,
    in_semantic: bool,
    inside: Surroundings,
    in_link: bool,
    candidate: bool,
    text: usize,
    links: usize,
}

fn is_semantic_container(element: &scraper::node::Element) -> bool {
    matches!(element.name(), "article" | "main")
        || element
            .attr("role")
            .is_some_and(|role| role.eq_ignore_ascii_case("main"))
}

fn body_element(html: &Html) -> Option<ElementRef<'_>> {
    static BODY: std::sync::OnceLock<scraper::Selector> = std::sync::OnceLock::new();
    html.select(BODY.get_or_init(|| scraper::Selector::parse("body").expect("static selector")))
        .next()
}

fn body_text(html: &Html) -> Option<String> {
    body_element(html).map(readable_text)
}

fn readable_text(element: ElementRef<'_>) -> String {
    readable_text_with_tables(element, Surroundings::of(element), MAX_TABLE_NESTING)
}

/// Which enclosing elements decide whether a header or footer is content.
///
/// Walks carry this down: looking it up from each element would cost the
/// depth of the document every time.
#[derive(Clone, Copy, Default)]
struct Surroundings {
    /// Inside an article, a main container, a quotation or a figure.
    content: bool,
    /// Inside a quotation or a figure.
    quotation: bool,
}

impl Surroundings {
    /// The surroundings of `element`, from its ancestors.
    fn of(element: ElementRef<'_>) -> Self {
        element
            .ancestors()
            .filter_map(ElementRef::wrap)
            .fold(Self::default(), Self::inside)
    }

    /// The surroundings of the children of `element`.
    fn inside(self, element: ElementRef<'_>) -> Self {
        let value = element.value();
        let quotation = self.quotation || matches!(value.name(), "blockquote" | "figure");
        Self {
            content: self.content || quotation || is_semantic_container(value),
            quotation,
        }
    }
}

const MAX_TABLE_NESTING: usize = 4;

fn readable_text_with_tables(
    element: ElementRef<'_>,
    around: Surroundings,
    table_budget: usize,
) -> String {
    let mut segments = Vec::new();
    collect_text(element, around, &mut segments, table_budget);
    join_lines(&segments)
}

/// A piece of extracted text, before whitespace is normalised.
enum Segment {
    /// Flowing text whose whitespace collapses.
    Flow(String),
    /// A block boundary: the following text starts on a new line.
    Break,
    /// Preformatted text whose lines and indentation are kept.
    Pre(String),
}

/// Elements that start and end a line of their own.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "section",
    "summary",
    "tr",
    "ul",
];

/// A step of the walk: visit a node, or close the block it opened.
enum Step<N> {
    Enter(N),
    Break,
}

/// Collect every text node under the element except non-content subtrees,
/// marking block boundaries and keeping `<pre>` text verbatim.
///
/// The walk is iterative so that a deeply nested page cannot overflow the
/// stack of the process that extracts its text.
fn collect_text(
    element: ElementRef<'_>,
    around: Surroundings,
    out: &mut Vec<Segment>,
    table_budget: usize,
) {
    let mut stack = vec![Step::Enter((*element, around))];
    while let Some(step) = stack.pop() {
        let (node, around) = match step {
            Step::Break => {
                out.push(Segment::Break);
                continue;
            }
            Step::Enter(entered) => entered,
        };
        if let Some(text) = node.value().as_text() {
            out.push(Segment::Flow(text.to_string()));
            continue;
        }
        let mut inside = around;
        if let Some(element) = ElementRef::wrap(node) {
            let name = element.value().name();
            if NON_CONTENT.contains(&name)
                || repeats_a_formula(&element)
                || is_page_chrome(&element, around)
                || is_boilerplate(&element)
            {
                continue;
            }
            match name {
                "br" => {
                    out.push(Segment::Break);
                    continue;
                }
                "pre" => {
                    out.push(Segment::Pre(preformatted_text(element, around)));
                    continue;
                }
                "table" if table_budget > 0 => {
                    let table = render_table(element, around, table_budget - 1);
                    out.push(Segment::Pre(table));
                    continue;
                }
                "math" => {
                    out.push(Segment::Flow(math_text(element)));
                    continue;
                }
                _ if BLOCKS.contains(&name) => {
                    out.push(Segment::Break);
                    stack.push(Step::Break);
                }
                _ => {}
            }
            inside = around.inside(element);
        }
        let children = node.children().rev();
        stack.extend(children.map(|child| Step::Enter((child, inside))));
    }
}

/// Navigation, footers and explicitly hidden subtrees are page chrome, not
/// article text. Only structural signals are used: class names such as
/// `related` or `social` also appear in legitimate prose.
///
/// A `<footer>` inside a quotation or a figure is the attribution of that block
/// rather than the footer of the page, and the header of an article or a
/// quotation belongs to it, so both are part of the text.
fn is_page_chrome(element: &ElementRef<'_>, around: Surroundings) -> bool {
    let value = element.value();
    if value.name() == "nav" {
        return true;
    }
    if value.name() == "aside" && !around.content {
        return true;
    }
    if value.name() == "footer" && !around.quotation {
        return true;
    }
    if value.name() == "header" && !around.content {
        return true;
    }
    if value.attr("hidden").is_some() {
        return true;
    }
    if value
        .attr("aria-hidden")
        .is_some_and(|hidden| hidden.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    value.attr("role").is_some_and(|role| {
        let role = role.to_ascii_lowercase();
        matches!(
            role.as_str(),
            "navigation" | "banner" | "contentinfo" | "search"
        ) || (role == "complementary" && !around.content)
    })
}

/// Names that mark advertising, a consent banner or a subscription box. They
/// are unambiguous where words such as `related` or `social` also appear in
/// legitimate prose, so only these are matched against `class` and `id`.
const BOILERPLATE_NAMES: &[&str] = &[
    "ad",
    "ads",
    "adslot",
    "advert",
    "advertisement",
    "sponsor",
    "sponsored",
    "cookie",
    "consent",
    "gdpr",
    "newsletter",
    "subscribe",
];

/// Id words that mark a banner or slot even when a heading repeats the id.
const BANNER_WORDS: &[&str] = &[
    "banner",
    "consent",
    "notice",
    "popup",
    "modal",
    "overlay",
    "bar",
    "signup",
    "slot",
    "unit",
    "wrapper",
    "container",
];

/// Caps the nodes read from one heading so a hostile page stays cheap.
const MAX_HEADING_NODES: usize = 64;

/// An advertising, consent or subscription block that no structural signal
/// marks: pages name these in `class` and `id` instead of using `role`.
fn is_boilerplate(element: &ElementRef<'_>) -> bool {
    let value = element.value();
    // A flag such as `ad-free` on the page root does not make the page an ad.
    if matches!(value.name(), "html" | "body") {
        return false;
    }
    value
        .attr("class")
        .is_some_and(|classes| classes.split_whitespace().any(is_boilerplate_name))
        || value.attr("id").is_some_and(|id| {
            id.split_whitespace().any(is_boilerplate_name) && !is_named_by_heading(element, id)
        })
}

fn is_boilerplate_name(name: &str) -> bool {
    name.split('-').next().is_some_and(|head| {
        BOILERPLATE_NAMES
            .iter()
            .any(|known| head.eq_ignore_ascii_case(known))
    })
}

/// Whether `id` is the slug of this element's own heading, as documentation
/// tools generate it.
fn is_named_by_heading(element: &ElementRef<'_>, id: &str) -> bool {
    let banner = id.split('-').skip(1).any(|word| {
        BANNER_WORDS
            .iter()
            .any(|known| word.eq_ignore_ascii_case(known))
    });
    if banner {
        return false;
    }
    let heading = match element.value().name() {
        name if is_heading(name) => Some(*element),
        "section" | "div" => own_heading(*element),
        _ => None,
    };
    heading.is_some_and(|heading| {
        let text = heading
            .descendants()
            .take(MAX_HEADING_NODES)
            .filter_map(|node| node.value().as_text())
            .flat_map(|text| text.chars());
        slug(text).eq(slug(id.chars()))
    })
}

fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// The first heading among the children, looking through `<header>` wrappers
/// but never into a nested section, which owns its headings.
fn own_heading(element: ElementRef<'_>) -> Option<ElementRef<'_>> {
    element
        .children()
        .filter_map(ElementRef::wrap)
        .find_map(|child| match child.value().name() {
            "header" | "hgroup" => child
                .children()
                .filter_map(ElementRef::wrap)
                .find(|inner| is_heading(inner.value().name())),
            name => is_heading(name).then_some(child),
        })
}

/// Lowercase alphanumeric words joined by single hyphens, produced lazily.
fn slug(chars: impl Iterator<Item = char>) -> impl Iterator<Item = char> {
    let mut started = false;
    let mut gap = false;
    chars.flat_map(move |character| {
        if !character.is_alphanumeric() {
            gap = started;
            return None.into_iter().chain(None.into_iter().flatten());
        }
        started = true;
        let hyphen = std::mem::take(&mut gap).then_some('-');
        hyphen
            .into_iter()
            .chain(Some(character.to_lowercase()).into_iter().flatten())
    })
}

/// Renderers paint a formula twice: KaTeX keeps the MathML plus a visual HTML
/// copy, MathJax adds an assistive copy. Only one of them may reach the text.
fn repeats_a_formula(element: &ElementRef<'_>) -> bool {
    if matches!(
        element.value().name(),
        "mjx-assistive-mml" | "mjx-assistive"
    ) {
        return true;
    }
    element.value().attr("class").is_some_and(|classes| {
        classes
            .split_whitespace()
            .any(|class| matches!(class, "katex-html" | "MJX-TEX"))
    })
}

/// The readable text of one formula: the original TeX annotation when the
/// renderer left one, else the concatenated MathML text.
fn math_text(math: ElementRef<'_>) -> String {
    static ANNOTATION: std::sync::OnceLock<scraper::Selector> = std::sync::OnceLock::new();
    let selector = ANNOTATION.get_or_init(|| {
        scraper::Selector::parse("annotation").expect("static annotation selector")
    });
    if let Some(annotation) = math.select(selector).next() {
        let tex = normalise(&annotation.text().collect::<String>());
        if !tex.is_empty() {
            return tex;
        }
    }
    normalise(&math.text().collect::<String>())
}

/// Syntax-highlighting gutter cells and line-number spans are navigation for
/// the code, not part of the program text.
fn is_line_number(element: &ElementRef<'_>) -> bool {
    element.value().attr("class").is_some_and(|classes| {
        classes
            .split_whitespace()
            .any(|class| matches!(class, "lineno" | "line-number" | "hljs-ln-numbers"))
    })
}

/// The declared programming language of a `<pre>` block, bounded and safe for
/// use as an info string in a fenced code block.
fn code_language(pre: ElementRef<'_>) -> Option<String> {
    let mut elements = vec![pre];
    elements.extend(
        pre.descendants()
            .filter_map(ElementRef::wrap)
            .filter(|element| element.value().name() == "code"),
    );
    for element in elements {
        if let Some(language) = element.value().attr("data-lang").and_then(clean_language) {
            return Some(language);
        }
        let Some(classes) = element.value().attr("class") else {
            continue;
        };
        for class in classes.split_whitespace() {
            let language = class
                .strip_prefix("language-")
                .or_else(|| class.strip_prefix("lang-"))
                .or_else(|| class.strip_prefix("highlight-source-"))
                .and_then(clean_language);
            if let Some(language) = language {
                return Some(language);
            }
        }
    }
    None
}

fn clean_language(language: &str) -> Option<String> {
    let language: String = language
        .trim()
        .chars()
        .take(40)
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '#' | '-' | '_' | '.')
        })
        .collect();
    (!language.is_empty()).then_some(language)
}

/// The text of a `<pre>` subtree as written, without non-content subtrees;
/// `<br>` inside it is a line break. Syntax highlighting splits code into many
/// inline elements, so text nodes are joined without separators.
fn preformatted_text(pre: ElementRef<'_>, around: Surroundings) -> String {
    let mut out = String::new();
    let mut stack = vec![(*pre, around)];
    while let Some((node, around)) = stack.pop() {
        if let Some(text) = node.value().as_text() {
            out.push_str(text);
            continue;
        }
        let mut inside = around;
        if let Some(element) = ElementRef::wrap(node) {
            let name = element.value().name();
            if NON_CONTENT.contains(&name)
                || repeats_a_formula(&element)
                || is_page_chrome(&element, around)
                || is_boilerplate(&element)
                || is_line_number(&element)
            {
                continue;
            }
            if name == "br" {
                out.push('\n');
                continue;
            }
            inside = around.inside(element);
        }
        stack.extend(node.children().rev().map(|child| (child, inside)));
    }
    out
}

/// Largest table this renderer keeps: extra rows and columns are dropped so a
/// pathological page cannot turn extraction into unbounded text.
const MAX_TABLE_ROWS: usize = 200;
const MAX_TABLE_COLUMNS: usize = 32;
const MAX_TABLE_CELL_CHARS: usize = 160;

/// Render a table as Markdown-style rows so the columns stay readable.
///
/// Row and column boundaries are the information an AI agent needs from a
/// table; the flat text of a wide table otherwise reads as one run of words.
fn render_table(table: ElementRef<'_>, around: Surroundings, table_budget: usize) -> String {
    let mut rows = Vec::new();
    collect_rows(table, &mut rows, 0, false);
    let mut lines = Vec::new();
    // The caption names the table; the row walk never reaches it.
    if let Some(caption) = table
        .children()
        .filter_map(ElementRef::wrap)
        .find(|child| child.value().name() == "caption")
        .map(|caption| table_cell_text(caption, around, table_budget))
        .filter(|text| !text.is_empty())
    {
        lines.push(caption);
    }
    let mut rendered = Vec::new();
    let mut width = 0usize;
    for row in rows.iter().take(MAX_TABLE_ROWS) {
        let cells: Vec<ElementRef<'_>> = row
            .element
            .children()
            .filter_map(ElementRef::wrap)
            .filter(|cell| matches!(cell.value().name(), "td" | "th"))
            .collect();
        if cells.is_empty() {
            continue;
        }
        let header = row.header_section || cells.iter().all(|cell| cell.value().name() == "th");
        let mut text = Vec::new();
        for cell in cells {
            if text.len() >= MAX_TABLE_COLUMNS {
                break;
            }
            text.push(table_cell_text(cell, around, table_budget));
            let span = cell
                .value()
                .attr("colspan")
                .and_then(|span| span.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_TABLE_COLUMNS);
            // A spanning cell owns the first column; padding keeps every pipe
            // row rectangular without inventing duplicate values.
            for _ in 1..span {
                if text.len() < MAX_TABLE_COLUMNS {
                    text.push(String::new());
                }
            }
        }
        width = width.max(text.len());
        rendered.push((text, header));
    }
    let mut separated = false;
    for (mut text, header) in rendered {
        text.resize(width, String::new());
        lines.push(format!("| {} |", text.join(" | ")));
        if header && !separated {
            lines.push(format!("|{}", " --- |".repeat(width)));
            separated = true;
        }
    }
    lines.join("\n")
}

struct TableRow<'a> {
    element: ElementRef<'a>,
    header_section: bool,
}

/// Rows of `table` in document order, ignoring rows of nested tables.
fn collect_rows<'a>(
    element: ElementRef<'a>,
    rows: &mut Vec<TableRow<'a>>,
    depth: usize,
    in_thead: bool,
) {
    if depth > 8 || rows.len() >= MAX_TABLE_ROWS {
        return;
    }
    for child in element.children() {
        if rows.len() >= MAX_TABLE_ROWS {
            break;
        }
        let Some(child) = ElementRef::wrap(child) else {
            continue;
        };
        match child.value().name() {
            "tr" => rows.push(TableRow {
                element: child,
                header_section: in_thead,
            }),
            "table" => {}
            "thead" => collect_rows(child, rows, depth + 1, true),
            _ => collect_rows(child, rows, depth + 1, in_thead),
        }
    }
}

/// One cell on a single line: pipes escaped, newlines flattened, bounded.
fn table_cell_text(cell: ElementRef<'_>, around: Surroundings, table_budget: usize) -> String {
    let text = readable_text_with_tables(cell, around, table_budget);
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped = flat.replace('|', "\\|");
    truncate(&escaped, MAX_TABLE_CELL_CHARS)
}

/// Join the segments into lines: flowing text is normalised line by line and
/// empty lines are dropped. Preformatted blocks keep their lines and
/// indentation, minus trailing spaces and the blank lines around them.
fn join_lines(segments: &[Segment]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let flush = |line: &mut String, lines: &mut Vec<String>| {
        let collapsed = tidy(&normalise(line));
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
        line.clear();
    };
    for segment in segments {
        match segment {
            Segment::Flow(text) => {
                line.push_str(text);
                line.push(' ');
            }
            Segment::Break => flush(&mut line, &mut lines),
            Segment::Pre(text) => {
                flush(&mut line, &mut lines);
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                let pre: Vec<&str> = text.lines().map(str::trim_end).collect();
                let first = pre.iter().position(|line| !line.is_empty());
                let last = pre.iter().rposition(|line| !line.is_empty());
                if let (Some(first), Some(last)) = (first, last) {
                    lines.extend(pre[first..=last].iter().map(|line| line.to_string()));
                }
            }
        }
    }
    flush(&mut line, &mut lines);
    lines.join("\n")
}

/// Elements that carry no readable text even where they appear inside the
/// article body.
const NON_TEXTUAL: &[&str] = &[
    "area", "audio", "base", "canvas", "iframe", "input", "link", "map", "meta", "object", "param",
    "select", "source", "svg", "track", "video", "wbr",
];

/// The main content of the document rendered as Markdown, capped at `max`
/// characters.
///
/// The container is chosen like [`main_text_limited`], so the Markdown comes
/// from the article body rather than the page chrome. Headings, links, lists,
/// code fences, blockquotes, tables and emphasis keep their structure so an
/// agent can quote or follow them; `base` resolves relative `href`/`src` to
/// absolute URLs.
pub fn main_markdown(html: &Html, base: Option<&url::Url>, max: usize) -> String {
    main_markdown_limited(html, base, max).0
}

/// Most UTF-8 bytes of Markdown rendered, whatever the caller's character
/// limit, and the most one line may hold before whitespace is collapsed.
const MAX_MARKDOWN_BYTES: usize = 8 * 1024 * 1024;

/// Deepest list or quotation level shown as such; deeper ones keep their text
/// at this level, because every line repeats the markers of all its levels.
const MAX_VISIBLE_NESTING: usize = 16;

/// [`main_markdown`], and whether anything was cut.
pub(crate) fn main_markdown_limited(
    html: &Html,
    base: Option<&url::Url>,
    max: usize,
) -> (String, bool) {
    let Some(root) = main_container(html).or_else(|| body_element(html)) else {
        return (String::new(), false);
    };
    let mut renderer = Renderer {
        base,
        out: String::new(),
        last: None,
        // One past each limit is what tells the caller it was hit.
        room: max.saturating_add(1),
        byte_room: MAX_MARKDOWN_BYTES + 1,
        clipped: false,
        line: String::new(),
        line_prefix: String::new(),
        line_heading: false,
        lists: Vec::new(),
        list_epoch: 0,
        quotes: 0,
        marks: Vec::new(),
        in_code: false,
        anchors: Vec::new(),
    };
    renderer.render(root);
    let Renderer { out, clipped, .. } = renderer;
    let truncated = clipped || prefix_within(&out, max, MAX_MARKDOWN_BYTES).len() < out.len();
    let markdown = finish_markdown_within(&out, max, MAX_MARKDOWN_BYTES, clipped);
    (markdown, truncated)
}

pub(crate) fn code_fence(body: &str) -> String {
    let longest = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(3))
}

pub(crate) fn fence_marker(text: &str) -> Option<(char, usize)> {
    let text = text.trim_start();
    let marker = text.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let count = text
        .bytes()
        .take_while(|byte| *byte == marker as u8)
        .count();
    (count >= 3).then_some((marker, count))
}

pub(crate) fn closes_fence(text: &str, (marker, width): (char, usize)) -> bool {
    let text = text.trim_start();
    let count = text
        .bytes()
        .take_while(|byte| *byte == marker as u8)
        .count();
    count >= width && text[count..].trim().is_empty()
}

pub(crate) fn utf8_prefix(text: &str, max_chars: usize) -> &str {
    let end = text
        .char_indices()
        .nth(max_chars)
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

/// The longest prefix within both limits that splits no character.
fn prefix_within(text: &str, max_chars: usize, max_bytes: usize) -> &str {
    let prefix = utf8_prefix(text, max_chars);
    let mut end = prefix.len().min(max_bytes);
    while !prefix.is_char_boundary(end) {
        end -= 1;
    }
    &prefix[..end]
}

/// Prefers a complete Markdown line when the output limit cuts a document.
pub(crate) fn truncate_markdown(markdown: &str, max: usize) -> String {
    finish_markdown(markdown, max, false)
}

pub(crate) fn finish_markdown(markdown: &str, max: usize, clipped: bool) -> String {
    finish_markdown_within(markdown, max, usize::MAX, clipped)
}

/// [`finish_markdown`] that also keeps the result within `max_bytes`.
fn finish_markdown_within(markdown: &str, max: usize, max_bytes: usize, clipped: bool) -> String {
    const ELLIPSIS_BYTES: usize = '…'.len_utf8();
    let prefix = prefix_within(markdown, max, max_bytes);
    if max == 0 || (!clipped && prefix.len() == markdown.len()) {
        return prefix.to_string();
    }
    let prefix = prefix_within(prefix, max - 1, max_bytes.saturating_sub(ELLIPSIS_BYTES));
    let complete = prefix.rsplit_once('\n').map_or("", |(lines, _)| lines);
    let Some((marker, width)) = open_fence(complete) else {
        if complete.trim().is_empty() {
            return format!("{}…", prefix.trim_end());
        }
        return format!("{}\n…", complete.trim_end());
    };
    // The closing fence needs its line break and the ellipsis before it.
    let fence_bytes = width + 1 + ELLIPSIS_BYTES;
    if width + 2 >= max || fence_bytes >= max_bytes {
        return format!("{}…", prefix.trim_end());
    }
    let cut = prefix_within(prefix, max - width - 2, max_bytes - fence_bytes).trim_end();
    let mut out = format!("{cut}…");
    if open_fence(&out) == Some((marker, width)) {
        out.push('\n');
        out.extend(std::iter::repeat_n(marker, width));
    }
    out
}

fn open_fence(text: &str) -> Option<(char, usize)> {
    let mut open = None;
    for line in text.lines() {
        match open {
            Some(fence) if closes_fence(line, fence) => open = None,
            Some(_) => {}
            None => open = fence_marker(line),
        }
    }
    open
}

/// An open list on the renderer stack.
struct ListContext {
    ordered: bool,
    next: usize,
    /// Width of the current item's marker (`- ` is 2, `10. ` is 4): nested
    /// lists indent by it so they stay inside the parent item.
    item_width: usize,
}

/// An open emphasis or code marker: where in `line` it started, so an empty
/// marker can be rolled back instead of emitting `****`.
struct Mark {
    open: &'static str,
    close: &'static str,
    at: usize,
}

/// An open link marker and the URL its `](…)` will need on exit; `None` when
/// the `href` did not resolve and the text flows unmarked.
struct Anchor {
    url: Option<String>,
    at: usize,
}

/// What to schedule when an element opens: `Skip` drops the whole subtree,
/// `Exit(kind)` runs a closing action after its children, and `Open` only
/// walks the children.
enum Enter {
    Skip,
    Open,
    Exit(Exit),
}

/// The closing action an element left on the stack.
enum Exit {
    Anchor,
    Mark,
    Caption,
    Summary,
    List,
    Quote,
    Block,
}

/// A step of the Markdown walk: open a node, or run a closing action.
enum Walk<N> {
    Enter(N),
    Exit(Exit),
}

/// The block emitted last. List items carry the epoch of the top-level list
/// they belong to: items of the same list join with a single newline while a
/// new list starts after a blank line.
struct Block {
    quoted: bool,
    tight: Option<usize>,
}

/// Iterative DOM → Markdown renderer: the stack keeps the process stack safe
/// on deeply nested pages.
struct Renderer<'a> {
    base: Option<&'a url::Url>,
    out: String,
    last: Option<Block>,
    /// Characters `out` may still take; rendering stops when none are left.
    room: usize,
    /// UTF-8 bytes `out` may still take.
    byte_room: usize,
    /// The document went on past the room there was.
    clipped: bool,
    line: String,
    /// The `- ` or `3. ` marker of the list item being collected: it lives
    /// outside `line` because whitespace normalisation would drop the indent.
    line_prefix: String,
    /// `line` begins with a heading marker this renderer wrote — it is real
    /// markup, so the line-start escape must leave it alone.
    line_heading: bool,
    lists: Vec<ListContext>,
    /// Incremented when a list opens outside any other; sibling lists get
    /// different epochs so their items do not merge.
    list_epoch: usize,
    quotes: usize,
    marks: Vec<Mark>,
    /// One of `marks` is a code span.
    in_code: bool,
    anchors: Vec<Anchor>,
}

impl<'a> Renderer<'a> {
    fn render(&mut self, root: ElementRef<'_>) {
        let mut stack = vec![Walk::Enter((*root, Surroundings::of(root)))];
        while let Some(step) = stack.pop() {
            if self.is_full() || self.line.len() > MAX_MARKDOWN_BYTES {
                self.clipped = true;
                break;
            }
            let (node, around) = match step {
                Walk::Exit(kind) => {
                    self.exit(kind);
                    continue;
                }
                Walk::Enter(entered) => entered,
            };
            if let Some(text) = node.value().as_text() {
                self.text(&text.text);
                continue;
            }
            let mut inside = around;
            if let Some(element) = ElementRef::wrap(node) {
                match self.enter(&element, around) {
                    Enter::Skip => continue,
                    Enter::Open => {}
                    Enter::Exit(kind) => stack.push(Walk::Exit(kind)),
                }
                inside = around.inside(element);
            }
            let children = node.children().rev();
            stack.extend(children.map(|child| Walk::Enter((child, inside))));
        }
        self.flush_line();
    }

    /// The opening side of an element: block elements flush the current line,
    /// inline markers and links register themselves for their closing step,
    /// and rendered blocks (`pre`, `table`) emit without descending.
    fn enter(&mut self, element: &ElementRef<'_>, around: Surroundings) -> Enter {
        let name = element.value().name();
        if name == "input"
            && element
                .value()
                .attr("type")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("checkbox"))
        {
            self.line
                .push_str(if element.value().attr("checked").is_some() {
                    "[x] "
                } else {
                    "[ ] "
                });
            return Enter::Skip;
        }
        if NON_CONTENT.contains(&name)
            || NON_TEXTUAL.contains(&name)
            || repeats_a_formula(element)
            || is_page_chrome(element, around)
            || is_boilerplate(element)
        {
            return Enter::Skip;
        }
        match name {
            "br" => {
                self.line.push('\n');
                Enter::Skip
            }
            "hr" => {
                self.push_block("---");
                Enter::Skip
            }
            "pre" => {
                let code = preformatted_text(*element, around);
                let fence = code_fence(&code);
                let language = code_language(*element).unwrap_or_default();
                self.push_block(&format!(
                    "{fence}{language}\n{}\n{fence}",
                    code.trim_matches('\n')
                ));
                Enter::Skip
            }
            "table" => {
                self.push_block(&render_table(*element, around, MAX_TABLE_NESTING - 1));
                Enter::Skip
            }
            "math" => {
                // TeX like `a_b` or `x*(y)` would read as markup.
                self.line.push_str(&escape_text(&math_text(*element)));
                Enter::Skip
            }
            "img" => {
                self.image(element);
                Enter::Skip
            }
            "a" => {
                self.anchor(element);
                Enter::Exit(Exit::Anchor)
            }
            "strong" | "b" => {
                self.mark("**", "**");
                Enter::Exit(Exit::Mark)
            }
            "em" | "i" => {
                self.mark("*", "*");
                Enter::Exit(Exit::Mark)
            }
            "s" | "del" | "strike" => {
                self.mark("~~", "~~");
                Enter::Exit(Exit::Mark)
            }
            // A code span cannot contain another one.
            "code" | "kbd" | "samp" | "tt" if self.in_code => Enter::Open,
            "code" | "kbd" | "samp" | "tt" => {
                self.in_code = true;
                self.mark("`", "`");
                Enter::Exit(Exit::Mark)
            }
            "ul" | "ol" => {
                let index = element
                    .value()
                    .attr("start")
                    .and_then(|start| start.parse().ok())
                    .unwrap_or(1);
                self.flush_line();
                if self.lists.is_empty() {
                    self.list_epoch += 1;
                }
                self.lists.push(ListContext {
                    ordered: name == "ol",
                    next: index,
                    item_width: if name == "ol" {
                        index.checked_ilog10().map_or(1, |log| log as usize + 1) + 2
                    } else {
                        2
                    },
                });
                Enter::Exit(Exit::List)
            }
            "li" => {
                self.list_item(element);
                Enter::Exit(Exit::Block)
            }
            "blockquote" => {
                self.flush_line();
                self.quotes += 1;
                Enter::Exit(Exit::Quote)
            }
            "figcaption" => {
                self.flush_line();
                self.mark("*", "*");
                Enter::Exit(Exit::Caption)
            }
            "summary" => {
                self.flush_line();
                self.mark("**", "**");
                Enter::Exit(Exit::Summary)
            }
            "dd" => {
                self.flush_line();
                self.line_prefix = ": ".into();
                Enter::Exit(Exit::Block)
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.heading(name[1..].parse().unwrap_or(1));
                Enter::Exit(Exit::Block)
            }
            // Block containers split paragraphs — the boundary is emitted
            // on entry so text before a block child keeps its own line;
            // unknown inline elements (`span`, `abbr`, …) flow without one.
            _ if BLOCKS.contains(&name) => {
                self.flush_line();
                Enter::Exit(Exit::Block)
            }
            _ => Enter::Open,
        }
    }

    fn text(&mut self, raw: &str) {
        if self.in_code {
            self.line.push_str(raw);
        } else {
            self.line.push_str(&escape_text(raw));
        }
    }

    /// Emit a finished block: the line buffer is flushed first and blockquote
    /// depth prefixes every line.
    fn push_block(&mut self, block: &str) {
        self.flush_line();
        if block.is_empty() {
            return;
        }
        self.emit(block);
    }

    fn emit(&mut self, text: &str) {
        let tight = (!self.lists.is_empty()).then_some(self.list_epoch);
        // A list marker that never collected a line (the item opened with a
        // block such as a code fence or a nested list) is kept as a bare
        // marker line rather than silently dropped.
        if !self.line_prefix.is_empty() {
            let prefix = std::mem::take(&mut self.line_prefix);
            self.separate(Block {
                quoted: false,
                tight,
            });
            self.push(prefix.trim_end());
        }
        if self.quotes == 0 {
            self.separate(Block {
                // Text that happens to start like a quotation can continue it.
                quoted: text.starts_with('>'),
                tight,
            });
            self.push(text);
            return;
        }
        let quotes = self.quotes.min(MAX_VISIBLE_NESTING);
        // Consecutive quoted blocks merge into one quote joined by a `>`
        // rule instead of ending it and starting another. List items join
        // with a bare newline: a `>` rule between them would split the list.
        if self.last.as_ref().is_some_and(|last| last.quoted) {
            if self.lists.is_empty() {
                self.push("\n");
                self.push(&">".repeat(quotes));
            }
            self.push("\n");
        } else {
            self.separate(Block {
                quoted: true,
                tight: None,
            });
        }
        let prefix = "> ".repeat(quotes);
        for (index, line) in text.split('\n').enumerate() {
            if self.is_full() {
                break;
            }
            if index > 0 {
                self.push("\n");
            }
            self.push(&prefix);
            self.push(line);
        }
    }

    /// Starts `block` after the separator its list membership asks for.
    fn separate(&mut self, block: Block) {
        if let Some(last) = &self.last {
            let same_list = last.tight.is_some() && last.tight == block.tight;
            self.push(if same_list { "\n" } else { "\n\n" });
        }
        self.last = Some(block);
    }

    /// Appends as much of `text` as there is room for.
    fn push(&mut self, text: &str) {
        let fitting = prefix_within(text, self.room, self.byte_room);
        self.out.push_str(fitting);
        if fitting.len() < text.len() {
            self.clipped = true;
            // A later, narrower character must not slip in after the gap.
            self.room = 0;
            return;
        }
        self.room -= fitting.chars().count();
        self.byte_room -= fitting.len();
    }

    fn is_full(&self) -> bool {
        self.room == 0 || self.byte_room == 0
    }

    /// Close the inline buffer into a block line. A list item's `line_prefix`
    /// is applied here and continuation lines get its width as indent.
    ///
    /// A block boundary ends every open inline marker: marks and anchors
    /// cannot span a paragraph split, so their open markers are removed from
    /// the emitted line and their closing steps become no-ops. Leaving them
    /// would let a stale byte offset corrupt the *next* line.
    fn flush_line(&mut self) {
        let mut stray: Vec<(usize, usize)> = Vec::new();
        for mark in self.marks.drain(..) {
            stray.push((mark.at, mark.open.len()));
        }
        self.in_code = false;
        for anchor in self.anchors.drain(..) {
            if anchor.url.is_some() {
                stray.push((anchor.at, 1));
            }
        }
        if !stray.is_empty() {
            stray.sort_unstable();
            let mut kept = String::with_capacity(self.line.len());
            let mut from = 0;
            for (at, len) in stray {
                if at >= from && at + len <= self.line.len() {
                    kept.push_str(&self.line[from..at]);
                    from = at + len;
                }
            }
            kept.push_str(&self.line[from..]);
            self.line = kept;
        }
        let trusted_marker = std::mem::take(&mut self.line_heading);
        let line = std::mem::take(&mut self.line);
        let mut lines = line
            .split('\n')
            .map(|line| tidy(&normalise(line)))
            .filter(|line| !line.is_empty())
            .peekable();
        if lines.peek().is_none() {
            return;
        }
        let prefix = std::mem::take(&mut self.line_prefix);
        // Plain text that begins with a Markdown trigger is escaped so it
        // cannot mint a heading, list, quote or raw-HTML block — except
        // markup this renderer placed there itself.
        let escaped = prefix.is_empty() && !trusted_marker;
        let indent = " ".repeat(prefix.chars().count());
        let mut joined = prefix;
        // Every line repeats the indent, so stop at what can still be shown.
        let enough = self.room.saturating_mul(4).min(self.byte_room);
        for (index, line) in lines.enumerate() {
            if joined.len() > enough {
                break;
            }
            if index > 0 {
                joined.push('\n');
                joined.push_str(&indent);
            }
            if escaped {
                joined.push_str(&escape_leading(&line));
            } else {
                joined.push_str(&line);
            }
        }
        // A heading marker with no text is markup noise, not a heading.
        if joined.chars().all(|character| character == '#') {
            return;
        }
        self.emit(&joined);
    }

    /// Open an emphasis or code marker: text nodes inside it keep their
    /// position so an empty marker rolls back on close.
    fn mark(&mut self, open: &'static str, close: &'static str) {
        let at = self.line.len();
        self.line.push_str(open);
        self.marks.push(Mark { open, close, at });
    }

    fn close_mark(&mut self) {
        if let Some(mark) = self.marks.pop() {
            self.in_code &= mark.open != "`";
            let content = &self.line[mark.at + mark.open.len()..];
            if content.trim().is_empty() {
                // Only the open marker was added — or nothing but spaces.
                self.line.truncate(mark.at);
            } else if mark.open == "`" && content.contains('`') {
                // A backtick inside the code would end the span early: the
                // fence must outrun the content's longest backtick run, and
                // edge backticks need the padding space CommonMark asks for.
                let longest = content
                    .split(|character: char| character != '`')
                    .map(str::len)
                    .max()
                    .unwrap_or(0);
                let fence = "`".repeat(longest + 1);
                let pad = content.starts_with('`') || content.ends_with('`');
                let (open, close) = if pad {
                    (format!("{fence} "), format!(" {fence}"))
                } else {
                    (fence.clone(), fence)
                };
                self.line.replace_range(mark.at..mark.at + 1, &open);
                self.line.push_str(&close);
            } else {
                self.line.push_str(mark.close);
            }
        }
    }

    fn anchor(&mut self, element: &ElementRef<'_>) {
        let url = element
            .value()
            .attr("href")
            .and_then(|href| resolve_link(self.base, href));
        let at = self.line.len();
        if url.is_some() {
            self.line.push('[');
        }
        self.anchors.push(Anchor { url, at });
    }

    fn close_anchor(&mut self) {
        let Some(anchor) = self.anchors.pop() else {
            return;
        };
        match anchor.url {
            Some(url) if !self.line[anchor.at + 1..].trim().is_empty() => {
                self.line.push(']');
                push_link_destination(&mut self.line, &url);
            }
            Some(_) => {
                // No link text: drop the `[` rather than emit `[](u)`.
                self.line.truncate(anchor.at);
            }
            None => {}
        }
    }

    fn image(&mut self, element: &ElementRef<'_>) {
        let Some(url) = element
            .value()
            .attr("src")
            .and_then(|src| resolve_link(self.base, src))
        else {
            return;
        };
        let alt = element
            .value()
            .attr("alt")
            .map(|alt| escape_text(&normalise(alt)))
            .unwrap_or_default();
        self.line.push_str("![");
        self.line.push_str(&alt);
        self.line.push(']');
        push_link_destination(&mut self.line, &url);
    }

    fn list_item(&mut self, element: &ElementRef<'_>) {
        self.flush_line();
        // A nested list indents by the width of the parent item's marker —
        // `10. ` needs four columns where `- ` needs two — a fixed two
        // spaces would read as a sibling list under an ordered parent.
        let indent = " ".repeat(
            self.lists[..self.lists.len().saturating_sub(1)]
                .iter()
                .take(MAX_VISIBLE_NESTING)
                .map(|list| list.item_width)
                .sum::<usize>(),
        );
        let Some(list) = self.lists.last_mut() else {
            return;
        };
        // `<li value>` restarts the counter mid-list, like a browser does.
        if let Some(value) = element
            .value()
            .attr("value")
            .and_then(|value| value.parse().ok())
        {
            list.next = value;
        }
        let marker = if list.ordered {
            let index = list.next;
            list.next = list.next.saturating_add(1);
            format!("{index}. ")
        } else {
            "- ".to_string()
        };
        list.item_width = marker.len();
        self.line_prefix = format!("{indent}{marker}");
    }

    fn heading(&mut self, level: usize) {
        self.flush_line();
        self.line.push_str(&"#".repeat(level));
        self.line.push(' ');
        self.line_heading = true;
    }

    fn exit(&mut self, kind: Exit) {
        match kind {
            Exit::Anchor => self.close_anchor(),
            Exit::Mark => self.close_mark(),
            Exit::Caption | Exit::Summary => {
                self.close_mark();
                self.flush_line();
            }
            Exit::List => {
                self.flush_line();
                self.lists.pop();
            }
            Exit::Quote => {
                self.flush_line();
                self.quotes = self.quotes.saturating_sub(1);
            }
            Exit::Block => self.flush_line(),
        }
    }
}

/// Escape the characters Markdown would read as markup inside flowing text.
/// `!` is included: left unescaped, `text![x](u)` mints an image.
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '*' | '_' | '[' | ']' | '`' | '!') {
            out.push('\\');
        }
        out.push(character);
    }
    out
}

/// Escape a line's leading Markdown trigger so plain text cannot mint a
/// heading, list, quote, setext rule or raw-HTML block. The backslash goes
/// right before the trigger (`3\. x`, `\- x`) — escaping the line's first
/// byte would leave a `-` after whitespace still able to open a list.
/// Renderer markup (`line_prefix`, heading `#`) is real and never reaches
/// here.
fn escape_leading(text: &str) -> String {
    let rest = text.trim_start_matches(' ');
    let leading = text.len() - rest.len();
    let at = match rest.chars().next() {
        Some('#' | '>' | '+' | '<' | '~' | '-' | '=') => Some(leading),
        Some(character) if character.is_ascii_digit() => {
            // `1.` or `1)` at the start is an ordered-list marker.
            let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            matches!(rest[digits..].chars().next(), Some('.' | ')')).then_some(leading + digits)
        }
        _ => None,
    };
    match at {
        Some(at) => format!("{}\\{}", &text[..at], &text[at..]),
        None => text.to_string(),
    }
}

/// A link destination: `](url)` breaks on a literal `)` or space, which URLs
/// may legally carry — the `<>` form is immune to both.
fn push_link_destination(line: &mut String, url: &str) {
    line.push('(');
    if url.contains(['(', ')', ' ']) {
        line.push('<');
        line.push_str(url);
        line.push('>');
    } else {
        line.push_str(url);
    }
    line.push(')');
}

macro_rules! metadata_selector {
    ($css:literal) => {{
        static SELECTOR: std::sync::OnceLock<scraper::Selector> = std::sync::OnceLock::new();
        SELECTOR.get_or_init(|| scraper::Selector::parse($css).expect("static metadata selector"))
    }};
}

fn charset_parameter(content_type: &str) -> Option<&'static encoding_rs::Encoding> {
    split_quoted(content_type, b';')
        .into_iter()
        .skip(1)
        .find_map(|param| {
            let (key, value) = param.split_once('=')?;
            if !key.trim().eq_ignore_ascii_case("charset") {
                return None;
            }
            encoding_rs::Encoding::for_label(value.trim().trim_matches(['"', '\'']).as_bytes())
        })
}

pub(crate) fn declared_encoding(
    body: &[u8],
    content_type: &str,
) -> Option<&'static encoding_rs::Encoding> {
    if let Some(encoding) = charset_parameter(content_type) {
        return Some(encoding);
    }
    let head = &body[..body.len().min(1024)];
    if !head.windows(5).any(|w| w.eq_ignore_ascii_case(b"<meta")) {
        return None;
    }
    let html = parse_html(&String::from_utf8_lossy(head)).ok()?;
    html.select(metadata_selector!("meta")).find_map(|meta| {
        let element = meta.value();
        if let Some(label) = element.attr("charset") {
            return encoding_rs::Encoding::for_label(label.as_bytes());
        }
        if element
            .attr("http-equiv")?
            .trim()
            .eq_ignore_ascii_case("content-type")
        {
            return charset_parameter(element.attr("content")?);
        }
        None
    })
}

/// The URL relative addresses resolve against: a declared `<base href>`
/// wins over the served URL, exactly like a browser.
pub(crate) fn document_base(html: &Html, served: &str) -> Option<url::Url> {
    let served = url::Url::parse(served).ok()?;
    let selector = metadata_selector!("head base[href]");
    html.select(selector)
        .find_map(|element| element.value().attr("href"))
        .map_or(Some(served.clone()), |href| served.join(href).ok())
}

/// Resolve `href`/`src` against the page URL: only web URLs are linked, so
/// `javascript:` and `data:` attributes never reach the output.
fn resolve_link(base: Option<&url::Url>, value: &str) -> Option<String> {
    let url = match base {
        Some(base) => base.join(value.trim()).ok()?,
        None => url::Url::parse(value.trim()).ok()?,
    };
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// The page's `<title>`, or its `og:title` when the element is empty.
/// `head > title` scopes out SVG `<title>` elements in the body.
pub(crate) fn page_title(html: &Html) -> Option<String> {
    let title = metadata_selector!("head title");
    html.select(title)
        .find_map(|element| {
            let text = normalise(&element.text().collect::<String>());
            (!text.is_empty()).then_some(text)
        })
        .or_else(|| meta_property(html, "og:title"))
}

/// The page's `meta[name=description]`, or `og:description`. The `name`
/// attribute is compared case-insensitively like robots parsers do.
pub(crate) fn meta_description(html: &Html) -> Option<String> {
    let selector = metadata_selector!("meta[name]");
    html.select(selector)
        .filter(|element| {
            element
                .value()
                .attr("name")
                .is_some_and(|name| name.eq_ignore_ascii_case("description"))
        })
        .find_map(|element| {
            let text = normalise(element.value().attr("content")?);
            (!text.is_empty()).then_some(text)
        })
        .or_else(|| meta_property(html, "og:description"))
}

/// A `meta[property]` or `meta[name]` content value, first match wins.
fn meta_property(html: &Html, name: &str) -> Option<String> {
    let selector = metadata_selector!("meta[property],meta[name]");
    html.select(selector).find_map(|element| {
        if element.value().attr("property") != Some(name)
            && element.value().attr("name") != Some(name)
        {
            return None;
        }
        let text = normalise(element.value().attr("content")?);
        (!text.is_empty()).then_some(text)
    })
}

/// The declared author: `meta[name=author]` first (per HTML), then the
/// article and social variants sites actually emit.
pub(crate) fn page_author(html: &Html) -> Option<String> {
    meta_property(html, "author")
        .or_else(|| meta_property(html, "article:author"))
        .or_else(|| meta_property(html, "twitter:creator"))
}

/// The declared publication time: `article:published_time` (OpenGraph) with
/// the schema.org and Dublin Core spellings as fallbacks.
pub(crate) fn page_published(html: &Html) -> Option<String> {
    meta_property(html, "article:published_time")
        .or_else(|| meta_property(html, "datePublished"))
        .or_else(|| meta_property(html, "DC.date"))
        .or_else(|| meta_property(html, "og:published_time"))
}

/// The declared modification time: `article:modified_time`, then the
/// schema.org and OpenGraph update fields.
pub(crate) fn page_modified(html: &Html) -> Option<String> {
    meta_property(html, "article:modified_time")
        .or_else(|| meta_property(html, "dateModified"))
        .or_else(|| meta_property(html, "og:updated_time"))
}

/// Syndication feeds the page advertises through
/// `<link rel=alternate type="application/rss+xml|atom+xml|feed+json">`,
/// resolved like links, deduplicated, at most 8.
pub(crate) fn feed_links(html: &Html, base: Option<&url::Url>) -> Vec<String> {
    let selector = metadata_selector!("link[rel]");
    let mut seen = std::collections::BTreeSet::new();
    html.select(selector)
        .filter(|element| {
            element.value().attr("rel").is_some_and(|rel| {
                rel.split_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("alternate"))
            })
        })
        .filter(|element| {
            element.value().attr("type").is_some_and(|kind| {
                let kind = kind.trim();
                kind.eq_ignore_ascii_case("application/rss+xml")
                    || kind.eq_ignore_ascii_case("application/atom+xml")
                    || kind.eq_ignore_ascii_case("application/feed+json")
            })
        })
        .filter_map(|element| resolve_link(base, element.value().attr("href")?))
        .filter(|url| seen.insert(url.clone()))
        .take(8)
        .collect()
}

/// `link[rel=alternate][hreflang]` language variants, keyed by the declared
/// tag (`"fr"` → URL) — multilingual pages advertise their translations
/// this way, and `x-default` marks the language-agnostic choice. Resolved
/// like any link; first declaration per language wins, capped at 16.
pub(crate) fn language_alternates(
    html: &Html,
    base: Option<&url::Url>,
) -> std::collections::BTreeMap<String, String> {
    let selector = metadata_selector!("link[rel][hreflang]");
    html.select(selector)
        .filter(|element| {
            element.value().attr("rel").is_some_and(|rel| {
                rel.split_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("alternate"))
            })
        })
        .filter_map(|element| {
            let lang = element
                .value()
                .attr("hreflang")?
                .trim()
                .to_ascii_lowercase();
            let url = resolve_link(base, element.value().attr("href")?)?;
            (!lang.is_empty()).then_some((lang, url))
        })
        .fold(
            std::collections::BTreeMap::new(),
            |mut alternates, (lang, url)| {
                if alternates.len() < 16 {
                    alternates.entry(lang).or_insert(url);
                }
                alternates
            },
        )
}

/// Split an HTTP field value on a delimiter that sits outside `<...>` URI
/// brackets and double-quoted strings, honouring `\` escapes inside those
/// quotes — separators RFC 9110 leaves legal inside either span.
fn split_quoted(text: &str, delimiter: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut in_uri = false;
    let mut escaped = false;
    for (i, b) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if in_quote && b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            in_quote = !in_quote;
        } else if !in_quote && b == b'<' {
            in_uri = true;
        } else if !in_quote && b == b'>' {
            in_uri = false;
        } else if !in_quote && !in_uri && b == delimiter {
            parts.push(&text[start..i]);
            start = i + 1;
        }
    }
    parts.push(&text[start..]);
    parts
}

/// The `rel=next`/`rel=prev` targets of an RFC 8288 `Link:` response
/// header, resolved against the served URL — docs series and paginated
/// APIs advertise their neighbours there. Entries are split on commas
/// *outside* `<...>` and quoted strings; only the first 16 non-empty
/// entries are read and the first `next`/`prev` target wins, so a hostile
/// header cannot grow the answer or the parse cost.
pub(crate) fn pagination_links(header: &str, base: &url::Url) -> (Option<String>, Option<String>) {
    let mut next = None;
    let mut prev = None;
    for part in split_quoted(header, b',')
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .take(16)
    {
        if next.is_some() && prev.is_some() {
            break;
        }
        let Some(rest) = part.trim().strip_prefix('<') else {
            continue;
        };
        let Some((uri, params)) = rest.split_once('>') else {
            continue;
        };
        for param in split_quoted(params, b';') {
            let Some((key, value)) = param.split_once('=') else {
                continue;
            };
            if !key.trim().eq_ignore_ascii_case("rel") {
                continue;
            }
            for rel in value.trim().trim_matches('"').split_whitespace() {
                let slot = match rel.to_ascii_lowercase().as_str() {
                    "next" => &mut next,
                    "prev" => &mut prev,
                    _ => continue,
                };
                if slot.is_none() {
                    *slot = resolve_link(Some(base), uri);
                }
            }
        }
    }
    (next, prev)
}

/// Split a refresh `content` value on `;` outside single/double quotes —
/// `url='http://x/a;b'` keeps its semicolon the way a browser would.
fn refresh_parts(content: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut quote = 0u8;
    for (i, b) in content.bytes().enumerate() {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b';' {
            parts.push(&content[start..i]);
            start = i + 1;
        }
    }
    parts.push(&content[start..]);
    parts
}

/// The target of a `<meta http-equiv=refresh>` soft redirect —
/// `content="0;url=/next"`. A delay-only refresh (no `url=` part) has no
/// target: following it would loop on the same page. Resolved like a link,
/// so `javascript:` targets never reach the fetcher.
pub(crate) fn meta_refresh_target(html: &Html, base: Option<&url::Url>) -> Option<String> {
    let selector = metadata_selector!("meta[http-equiv]");
    html.select(selector)
        .filter(|element| {
            element
                .value()
                .attr("http-equiv")
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("refresh"))
        })
        .find_map(|element| {
            let content = element.value().attr("content")?;
            let target = refresh_parts(content)
                .into_iter()
                .map(str::trim)
                .find_map(|part| {
                    let (key, value) = part.split_once('=')?;
                    if !key.trim().eq_ignore_ascii_case("url") {
                        return None;
                    }
                    let value = value.trim().trim_matches(['\'', '"']);
                    (!value.is_empty()).then_some(value)
                })?;
            resolve_link(base, target)
        })
}

/// The page's lead image: `og:image` first, then the social variants
/// sites emit (`twitter:image`, `twitter:image:src`), resolved against
/// the served URL.
pub(crate) fn lead_image(html: &Html, base: Option<&url::Url>) -> Option<String> {
    meta_property(html, "og:image")
        .or_else(|| meta_property(html, "twitter:image"))
        .or_else(|| meta_property(html, "twitter:image:src"))
        .and_then(|href| resolve_link(base, &href))
}

/// The declared canonical URL of the page, resolved like a link. `rel` is a
/// token list compared case-insensitively: `rel="Canonical alternate"` counts.
pub(crate) fn canonical_url(html: &Html, base: Option<&url::Url>) -> Option<String> {
    let selector = metadata_selector!("link[rel]");
    html.select(selector)
        .filter(|element| {
            element.value().attr("rel").is_some_and(|rel| {
                rel.split_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("canonical"))
            })
        })
        .find_map(|element| element.value().attr("href"))
        .and_then(|href| resolve_link(base, href))
}

/// The page's declared language from `<html lang>`, when present.
pub(crate) fn page_language(html: &Html) -> Option<String> {
    let selector = metadata_selector!("html[lang]");
    html.select(selector)
        .find_map(|element| element.value().attr("lang"))
        .map(|lang| lang.trim().to_string())
        .filter(|lang| !lang.is_empty())
}

/// Drop the space that joining inline elements leaves before closing
/// punctuation (`config.yaml :` becomes `config.yaml:`).
fn tidy(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut pending = false;
    for character in line.chars() {
        if character == ' ' {
            pending = true;
            continue;
        }
        if pending {
            let tight = matches!(
                character,
                '.' | ',' | ':' | ';' | '!' | '?' | ')' | ']' | '%'
            ) && !(character == ']' && out.ends_with('['));
            if !tight && !out.is_empty() {
                out.push(' ');
            }
            pending = false;
        }
        out.push(character);
    }
    out
}

struct HighlightCandidate {
    score: (usize, usize, usize),
    index: usize,
    passage: String,
    lower: String,
}

impl HighlightCandidate {
    fn key(&self) -> (Reverse<(usize, usize, usize)>, usize) {
        (Reverse(self.score), self.index)
    }
}

impl PartialEq for HighlightCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for HighlightCandidate {}

impl PartialOrd for HighlightCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HighlightCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

struct HighlightKey<'a> {
    words: HashSet<&'a str>,
    numbers: Vec<(bool, &'a str)>,
    bigrams: Option<HashSet<(char, char)>>,
}

/// Extracts signed numeric tokens in order so swapped or negated numbers stay distinct.
/// Recognizes ASCII `-`, Unicode minus `−` (U+2212), and fullwidth `－` (U+FF0D).
fn signed_numbers(text: &str) -> Vec<(bool, &str)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let negative = text[..i]
                .chars()
                .next_back()
                .is_some_and(|ch| matches!(ch, '-' | '\u{2212}' | '\u{ff0d}'));
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push((negative, &text[start..i]));
        } else {
            i += 1;
        }
    }
    out
}

impl<'a> HighlightKey<'a> {
    fn new(lower: &'a str) -> Self {
        let words: HashSet<&'a str> = lower.split_whitespace().collect();
        let numbers = signed_numbers(lower);
        let token_count = lower.split_whitespace().take(3).count();
        let bigrams = (token_count <= 2 && lower.chars().any(is_cjk_letter))
            .then(|| cjk_bigrams(lower))
            .filter(|set| !set.is_empty());
        Self {
            words,
            numbers,
            bigrams,
        }
    }
}

fn cjk_bigrams(text: &str) -> HashSet<(char, char)> {
    let mut chars = text.chars().filter(|ch| ch.is_alphanumeric());
    let Some(mut prev) = chars.next() else {
        return HashSet::new();
    };
    let mut bigrams = HashSet::new();
    for ch in chars {
        bigrams.insert((prev, ch));
        prev = ch;
    }
    bigrams
}

fn near_duplicate(candidate: &HighlightKey<'_>, other: &HighlightKey<'_>) -> bool {
    if candidate.numbers != other.numbers {
        return false;
    }
    if let (Some(a), Some(b)) = (&candidate.bigrams, &other.bigrams) {
        let smaller = a.len().min(b.len());
        let shared = a.intersection(b).count();
        return smaller > 0 && 4 * shared >= 3 * smaller;
    }
    let shared = candidate.words.intersection(&other.words).count();
    let union = candidate.words.len() + other.words.len() - shared;
    union > 0 && 5 * shared >= 4 * union
}

/// Zero-allocation ASCII case-insensitive pre-filter over a raw span.
/// Uses AVX2 `term_hits_mask` under `native-kernels` to skip non-matching spans
/// before normalizing or lowercasing.
pub(crate) fn ascii_span_has_any_needle(hay: &[u8], needles_lower: &[&[u8]]) -> bool {
    #[cfg(feature = "native-kernels")]
    {
        crate::native_kernels::term_hits_mask(hay, needles_lower) != 0
    }
    #[cfg(not(feature = "native-kernels"))]
    {
        needles_lower.iter().any(|needle| {
            let nlen = needle.len();
            nlen > 0
                && hay.len() >= nlen
                && hay
                    .windows(nlen)
                    .any(|win| win.eq_ignore_ascii_case(needle))
        })
    }
}

/// Returns ranked query matches, preserving short code blocks.
pub fn extract_highlights(
    text: &str,
    query: &str,
    max_highlights: usize,
    max_chars: usize,
) -> Vec<String> {
    let text = prefix_within(text, 256 * 1024, 256 * 1024);
    let query = utf8_prefix(query, crate::query::MAX_QUERY_CHARS);
    if max_highlights == 0 || max_chars == 0 || text.trim().is_empty() || query.trim().is_empty() {
        return Vec::new();
    }
    let query = query.to_lowercase();
    let terms = highlight_terms(&query);
    if terms.is_empty() {
        return Vec::new();
    }
    let alias_groups = concept_alias_groups(&query);
    // Derive sound prefilter needles from `rank::term_prefilter_needles` so
    // inflections (`queries` -> `quer`) and alternate spellings (`c++` -> `cpp`)
    // are never dropped; bypass prefiltering when terms exceed the 32-bit mask.
    let ascii_needles: Option<Vec<&[u8]>> = if alias_groups.is_empty()
        && terms
            .keys()
            .all(|term| term.is_ascii() && !term.bytes().any(|b| b.is_ascii_whitespace()))
    {
        let mut needles: Vec<&[u8]> = Vec::new();
        for term in terms.keys() {
            let (root, spelled) = crate::results::rank::term_prefilter_needles(term);
            if !root.is_empty() && !needles.contains(&root.as_bytes()) {
                needles.push(root.as_bytes());
            }
            if let Some(alt) = spelled
                && !needles.contains(&alt.as_bytes())
            {
                needles.push(alt.as_bytes());
            }
        }
        (!needles.is_empty() && needles.len() <= 32).then_some(needles)
    } else {
        None
    };
    let terms: Vec<_> = terms
        .into_iter()
        .map(|(term, exact)| {
            let mut groups = 0u16;
            if term.is_ascii() {
                for (i, aliases) in alias_groups.iter().enumerate() {
                    if aliases.iter().any(|&alias| {
                        crate::results::rank::matches_term(term, alias)
                            || crate::results::rank::matches_term(alias, term)
                    }) {
                        groups |= 1 << i;
                    }
                }
            }
            (term, exact, groups)
        })
        .collect();
    let cap = max_highlights.saturating_mul(4).max(16);
    let mut ranked: BinaryHeap<HighlightCandidate> = BinaryHeap::new();
    let mut index = 0usize;
    for_each_highlight_span(text, |span, code| {
        let current_index = index;
        index += 1;
        // Skip normalizing/lowercasing ASCII spans that cannot match any ASCII query term.
        if let Some(needles) = &ascii_needles
            && span.is_ascii()
            && !ascii_span_has_any_needle(span.as_bytes(), needles)
        {
            return;
        }
        let passage = if code {
            span.to_owned()
        } else {
            normalise(span)
        };
        let lower = passage.to_lowercase();
        let mut excerpt = utf8_prefix(&passage, max_chars);
        let mut direct_hits = 0usize;
        let mut exact_direct_hits = 0usize;
        let mut alias_hits = 0usize;
        let mut first = lower.len();
        let mut covered = 0u16;
        for &(term, exact, groups) in &terms {
            if let Some(at) = crate::results::rank::term_match_offset(&lower, term) {
                direct_hits += 1;
                exact_direct_hits += usize::from(exact);
                first = first.min(at);
                covered |= groups;
            }
        }
        // An explicit abbreviation only covers its concept on spans where it matched.
        for (i, aliases) in alias_groups.iter().enumerate() {
            if covered & (1 << i) != 0 {
                continue;
            }
            if let Some(at) = aliases
                .iter()
                .filter_map(|alias| crate::results::rank::term_match_offset(&lower, alias))
                .min()
            {
                first = first.min(at);
                alias_hits += 1;
            }
        }
        if direct_hits == 0 && alias_hits == 0 {
            return;
        }
        // Literal hits outweigh alias hits 4:3, so one direct match beats one
        // alias match while two alias hits beat a single literal hit.
        let score = (
            direct_hits * 4 + alias_hits * 3,
            direct_hits,
            exact_direct_hits,
        );
        if ranked.len() == cap
            && let Some(worst) = ranked.peek()
            && (Reverse(score), current_index) >= worst.key()
        {
            return;
        }
        // Map the lowercase offset back first: case conversion can change the
        // byte length in either direction, so the two offsets are not comparable.
        let start = passage
            .char_indices()
            .flat_map(|(at, ch)| ch.to_lowercase().map(move |_| at))
            .nth(lower[..first].chars().count())
            .unwrap_or(0);
        if first < lower.len() && start >= excerpt.len() {
            let from = passage[..start]
                .char_indices()
                .rev()
                .take(max_chars / 4)
                .last()
                .map_or(start, |(at, _)| at);
            excerpt = utf8_prefix(&passage[from..], max_chars);
        }
        if ranked.len() == cap {
            ranked.pop();
        }
        ranked.push(HighlightCandidate {
            score,
            index: current_index,
            passage: excerpt.to_owned(),
            lower: excerpt.to_lowercase(),
        });
    });
    let ranked = ranked.into_sorted_vec();
    let mut selected: Vec<HighlightKey<'_>> = Vec::new();
    let mut highlights = Vec::new();
    for candidate in &ranked {
        let key = HighlightKey::new(&candidate.lower);
        if selected.iter().any(|other| near_duplicate(&key, other)) {
            continue;
        }
        selected.push(key);
        highlights.push(candidate.passage.clone());
        if highlights.len() == max_highlights {
            break;
        }
    }
    highlights
}

fn highlight_terms(query: &str) -> HashMap<&str, bool> {
    const MAX_TERMS: usize = 64;
    let mut terms = HashMap::new();
    for term in query.split_whitespace() {
        if term.chars().nth(1).is_some() || term.chars().any(is_cjk_letter) {
            terms.insert(term, true);
            if terms.len() == MAX_TERMS {
                return terms;
            }
        }
    }
    if !query.chars().any(is_cjk_letter) {
        return terms;
    }
    for run in query.split(|c| !is_cjk_letter(c)) {
        let mut previous = None;
        for (index, c) in run.char_indices() {
            if let Some(start) = previous {
                terms
                    .entry(&run[start..index + c.len_utf8()])
                    .or_insert(false);
                if terms.len() == MAX_TERMS {
                    return terms;
                }
            }
            previous = Some(index);
        }
    }
    terms
}

fn concept_alias_groups(query: &str) -> Vec<Vec<&'static str>> {
    const MAX_ALIAS_GROUPS: usize = 12;
    if query.is_ascii() {
        return Vec::new();
    }
    let mut groups = Vec::new();
    for group in crate::query::CONCEPTS
        .iter()
        .chain(crate::query::TECH_CONCEPTS)
    {
        if groups.len() >= MAX_ALIAS_GROUPS {
            break;
        }
        if !group
            .iter()
            .any(|&alias| !alias.is_ascii() && query.contains(alias))
        {
            continue;
        }
        let aliases: Vec<&'static str> = group
            .iter()
            .copied()
            .filter(|alias| alias.is_ascii())
            .collect();
        if !aliases.is_empty() {
            groups.push(aliases);
        }
    }
    groups
}

fn for_each_highlight_span<'a>(text: &'a str, mut visit: impl FnMut(&'a str, bool)) {
    // Cap boilerplate deduplication memory while still scanning the full 256 KiB slice.
    const MAX_SEEN_SPANS: usize = 4_096;
    let mut seen = HashSet::new();
    let mut push = |span: &'a str, code: bool| {
        if !span.is_empty() && !seen.contains(span) {
            if seen.len() < MAX_SEEN_SPANS {
                seen.insert(span);
            }
            visit(span, code);
        }
    };
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        if let Some(fence) = fence_marker(line) {
            for next in lines.by_ref() {
                offset += next.len();
                if closes_fence(next, fence) {
                    break;
                }
            }
            push(text[start..offset].trim_end_matches(['\r', '\n']), true);
            continue;
        }
        let mut from = 0;
        for (at, ch) in line.match_indices(['.', '!', '?', '。', '！', '？']) {
            let end = at + ch.len();
            let mut cut = at;
            if ch.is_ascii() {
                let tail = &line[end..];
                let after =
                    tail.trim_start_matches(['"', '\'', ')', ']', '}', '”', '’', '」', '』']);
                if !after.is_empty()
                    && !after.starts_with(char::is_whitespace)
                    && !after.starts_with(is_cjk_letter)
                {
                    continue;
                }
                if after.len() != tail.len() {
                    cut = line.len() - after.len();
                }
            }
            push(line[from..cut].trim(), false);
            from = cut.max(end);
        }
        push(line[from..].trim(), false);
    }
}

#[cfg(test)]
fn highlight_spans(text: &str) -> Vec<(&str, bool)> {
    let mut spans = Vec::new();
    for_each_highlight_span(text, |span, code| spans.push((span, code)));
    spans
}

fn is_cjk_letter(character: char) -> bool {
    // Han, kana and Hangul blocks also contain marks and punctuation.
    character.is_alphabetic()
        && matches!(
            character as u32,
            0x1100..=0x11ff
                | 0x3040..=0x30ff
                | 0x3130..=0x318f
                | 0x31f0..=0x31ff
                | 0x3400..=0x4dbf
                | 0x4e00..=0x9fff
                | 0xa960..=0xa97f
                | 0xac00..=0xd7ff
                | 0xf900..=0xfaff
                | 0xff66..=0xff9d
                | 0x1aff0..=0x1afff
                | 0x1b000..=0x1b16f
                | 0x20000..=0x2ee5f
                | 0x2f800..=0x2fa1f
                | 0x30000..=0x323af
        )
}

/// Collapse whitespace and drop empty lines.
pub(crate) fn normalise(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_preserve_dotted_names_versions_and_urls() {
        let sentence = "See tokio.spawn v1.8.0 at docs.python.org/3.14/example.html?q=a!b";
        let text = format!("Intro. {sentence}. More details.");
        assert_eq!(extract_highlights(&text, "tokio", 3, 200), [sentence]);
        assert_eq!(
            extract_highlights("He said “Rust!” Next sentence.", "Rust", 3, 200),
            ["He said “Rust!”"]
        );
    }

    #[test]
    fn highlights_keep_short_fenced_code_intact() {
        for fence in ["```", "~~~"] {
            let block = format!(
                "{fence}rust\nfn run() {{\n    // Wait.\n\n    tokio.spawn(task);\n}}\n{fence}"
            );
            let text = format!("Intro\n{block}\nMore text");
            assert_eq!(
                extract_highlights(&text, "tokio", 3, block.chars().count()),
                [block]
            );
        }
    }

    #[test]
    fn highlights_find_late_english_and_japanese_evidence() {
        let text = format!(
            "{}The treaty was signed in 1877. 大学は1877年に創立しました。",
            "Introduction. ".repeat(800)
        );
        assert_eq!(
            extract_highlights(&text, "treaty", 3, 100),
            ["The treaty was signed in 1877"]
        );
        assert_eq!(
            extract_highlights(&text, "東京大学の創立年", 3, 100),
            ["大学は1877年に創立しました"]
        );
        let long = format!("{} rust ownership", "日本語 ".repeat(3000));
        assert!(extract_highlights(&long, "ownership", 1, 80)[0].ends_with("rust ownership"));
    }

    #[test]
    fn highlights_compare_offsets_in_the_original_text_after_case_conversion() {
        // `İ` lowercases to `i` + U+0307, so its lowercase offset runs ahead of
        // the original one and the excerpt bound must be checked after mapping.
        let text = format!("{}needle", "İstanbul ".repeat(6));
        assert_eq!(
            extract_highlights(&text, "needle", 1, text.chars().count()),
            [text.as_str()]
        );
        let cut = extract_highlights(&text, "needle", 1, 40);
        assert_eq!(cut.len(), 1);
        assert!(cut[0].ends_with("needle"), "{cut:?}");
    }

    #[test]
    fn highlights_expand_cjk_concepts_and_rank_direct_matches_first() {
        let text = "Use async functions. See the docs. Borrowing is safe. 非同期処理。";
        assert_eq!(
            extract_highlights(text, "非同期", 3, 80),
            ["非同期処理", "Use async functions"]
        );
        assert_eq!(
            extract_highlights(text, "借用", 3, 80),
            ["Borrowing is safe"]
        );
        assert_eq!(
            extract_highlights(text, "ドキュメント", 3, 80),
            ["See the docs"]
        );
    }

    #[test]
    fn highlights_match_english_concept_aliases_for_cjk_queries() {
        let page = concat!(
            "Rust is a systems language.\n",
            "Ownership guarantees memory safety in Rust programs.\n",
            "Borrowing prevents data races.",
        );
        assert_eq!(
            extract_highlights(page, "所有権 メモリ安全", 3, 200),
            ["Ownership guarantees memory safety in Rust programs"]
        );
        // Equal match counts prefer literal Japanese evidence over alias-only lines.
        let mixed = "Ownership guarantees memory safety. 所有権はメモリ安全を保証します。";
        assert_eq!(
            extract_highlights(mixed, "所有権 メモリ安全", 3, 200),
            [
                "所有権はメモリ安全を保証します",
                "Ownership guarantees memory safety"
            ]
        );
        // One literal hit (weight 4) beats an earlier alias-only hit (weight 3).
        let cats = "Traits are fast. 猫が可愛い。";
        assert_eq!(
            extract_highlights(cats, "猫 トレイト", 3, 200),
            ["猫が可愛い", "Traits are fast"]
        );
        // Multi-word English concept phrases still match.
        assert_eq!(
            extract_highlights("Machine learning is widely used.", "機械学習", 3, 200),
            ["Machine learning is widely used"]
        );
        assert_eq!(
            extract_highlights("Artificial intelligence is a field.", "인공지능", 1, 100),
            ["Artificial intelligence is a field"]
        );
        assert_eq!(
            extract_highlights("Machine learning is widely used.", "ml 機械学習", 1, 100),
            ["Machine learning is widely used"]
        );
        assert_eq!(
            extract_highlights(
                "Rust works. ML and machine learning.",
                "rust ml 機械学習",
                2,
                100
            ),
            ["Rust works", "ML and machine learning"]
        );
        // Inflected aliases share the direct hit.
        let dedup = "The rust book. A hook runs.";
        assert_eq!(
            extract_highlights(dedup, "rust hook フック", 2, 200),
            ["The rust book", "A hook runs"]
        );
        // Two alias hits (6) outrank one literal hit (4) on an English page.
        let rich = "Rust is a compiled language. Async programs need good docs.";
        assert_eq!(
            extract_highlights(rich, "rust 非同期 ドキュメント", 3, 200),
            [
                "Async programs need good docs",
                "Rust is a compiled language"
            ]
        );
        // Pure-ASCII queries keep literal-only scoring and index tie-breaks.
        assert_eq!(
            extract_highlights(rich, "rust docs", 3, 200),
            [
                "Rust is a compiled language",
                "Async programs need good docs"
            ]
        );
    }

    #[test]
    fn highlights_preserve_plural_phrases_and_mixed_queries() {
        for (query, target) in [
            ("大規模言語モデル", "Large language models hallucinate"),
            ("画像処理装置", "Graphics processing units"),
            ("중앙 처리 장치", "Central processing units"),
            ("model 大規模言語モデル", "An LLM predicts tokens"),
            ("asyncによる非同期処理", "Async functions"),
        ] {
            assert_eq!(
                extract_highlights(target, query, 1, 100),
                [target],
                "{query}"
            );
        }
    }

    #[test]
    fn highlight_window_uses_word_boundaries_and_inflections() {
        for (query, decoy, target) in [
            ("ジェネリクス", "nongeneric", "generic parameter"),
            ("queries", "querulous", "query plan"),
            ("c++", "mycpp", "cpp compiler"),
            (".net", "example.net", "dotnet runtime"),
        ] {
            let page = format!("{decoy} {}{target} details", "İ background ".repeat(16));
            let hits = extract_highlights(&page, query, 1, 64);
            assert!(
                hits.first().is_some_and(|hit| hit.contains(target)),
                "{query}: {hits:?}"
            );
        }
    }

    #[test]
    fn highlights_deduplicate_and_bound_untrusted_input() {
        let text =
            "Rust has one owner. RUST  has one owner. Rust has one owner here. Rust borrows.";
        assert_eq!(
            extract_highlights(text, "rust", 3, 50),
            ["Rust has one owner", "Rust borrows"]
        );
        assert_eq!(
            extract_highlights("Rust works.", "rust", usize::MAX, 50),
            ["Rust works"]
        );
        assert!(extract_highlights(text, " ", 3, 50).is_empty());
        assert!(extract_highlights(text, "rust", 0, 50).is_empty());
        assert!(extract_highlights(text, "rust", 3, 0).is_empty());
        assert!(extract_highlights("  ", "rust", 3, 50).is_empty());
        let huge = format!("{}。rust", "猫".repeat(256 * 1024 / 3 + 1));
        assert!(extract_highlights(&huge, "rust", 3, 50).is_empty());
        let lines = (0..700)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(highlight_spans(&lines).len(), 700);
    }

    #[test]
    fn highlights_find_evidence_past_700_distinct_sentences() {
        let mut text = (0..700)
            .map(|n| format!("Filler sentence number {n}."))
            .collect::<Vec<_>>()
            .join(" ");
        text.push_str(" Crucial needle evidence appears here.");
        assert_eq!(
            extract_highlights(&text, "needle", 3, 100),
            ["Crucial needle evidence appears here"]
        );
    }

    #[test]
    fn highlights_deduplicate_near_identical_unspaced_japanese_passages() {
        let text = concat!(
            "Rustの所有権システムはメモリ安全性をコンパイル時に保証します。",
            "Rustの所有権システムはメモリ安全性をコンパイル時に保証しています。",
            "Rustの非同期ランタイムは軽量なタスクを効率よく実行します。",
        );
        assert_eq!(
            extract_highlights(text, "Rust", 3, 100),
            [
                "Rustの所有権システムはメモリ安全性をコンパイル時に保証します",
                "Rustの非同期ランタイムは軽量なタスクを効率よく実行します",
            ]
        );
    }

    #[test]
    fn link_header_parses_next_and_prev() {
        let base = url::Url::parse("https://example.com/docs/1").unwrap();
        let (next, prev) = pagination_links(
            r#"</docs/2>; rel="next", </docs/0>; rel="prev"; title="Start", <https://cdn.example.com/f>; rel="preconnect""#,
            &base,
        );
        assert_eq!(next.as_deref(), Some("https://example.com/docs/2"));
        assert_eq!(prev.as_deref(), Some("https://example.com/docs/0"));
    }

    #[test]
    fn link_header_tolerates_quoted_commas_and_space_lists() {
        let base = url::Url::parse("https://example.com/p").unwrap();
        // A comma inside a quoted parameter must not start a new entry, and
        // `rel="next alternate"` is a space-separated token list.
        let (next, _) = pagination_links(
            r#"<https://a.test/x>; title="a, b"; rel=alternate, </p2>; rel="next alternate""#,
            &base,
        );
        assert_eq!(next.as_deref(), Some("https://example.com/p2"));
    }

    #[test]
    fn link_header_is_bounded_and_filters_non_http() {
        let base = url::Url::parse("https://example.com/p").unwrap();
        let mut header = "<javascript:alert(1)>; rel=next, <data:x>; rel=prev".to_string();
        for index in 0..40 {
            header.push_str(&format!(", </{index}>; rel=alternate"));
        }
        let (next, prev) = pagination_links(&header, &base);
        // Non-web schemes resolve to nothing; the first valid wins and the
        // parse never walks past 16 entries.
        assert_eq!(next, None);
        assert_eq!(prev, None);
    }

    #[test]
    fn link_header_keeps_a_comma_inside_the_uri_brackets() {
        let base = url::Url::parse("https://example.com/").unwrap();
        // A comma is a legal URI sub-delimiter: it only separates entries
        // when it sits outside the <...> brackets.
        let (next, _) = pagination_links(r#"</items?after=a,b>; rel="next""#, &base);
        assert_eq!(next.as_deref(), Some("https://example.com/items?after=a,b"));
    }

    #[test]
    fn link_header_ignores_rel_looking_text_inside_a_quoted_param() {
        let base = url::Url::parse("https://example.com/").unwrap();
        let (next, _) = pagination_links(r#"</p2>; title="x;rel=next""#, &base);
        assert_eq!(next, None);
    }

    #[test]
    fn link_header_respects_an_escaped_quote() {
        let base = url::Url::parse("https://example.com/").unwrap();
        // `title="a\",b"` is one quoted value; the comma inside it must
        // not split the entry before its real rel=next.
        let (next, _) = pagination_links(r#"</u>; title="a\",b"; rel=next"#, &base);
        assert_eq!(next.as_deref(), Some("https://example.com/u"));
    }

    #[test]
    fn a_quoted_refresh_url_keeps_its_semicolon() {
        let html = Html::parse_document(
            r#"<meta http-equiv="refresh" content="0;url='http://x.test/a;b'">"#,
        );
        let base = url::Url::parse("http://x.test/").unwrap();
        assert_eq!(
            meta_refresh_target(&html, Some(&base)).as_deref(),
            Some("http://x.test/a;b")
        );
    }

    #[test]
    fn article_wins_over_body() {
        let html = Html::parse_document(
            "<html><body><nav>menu</nav><article><p>Hello   world</p></article></body></html>",
        );
        assert_eq!(main_text(&html), "Hello world");
    }

    #[test]
    fn plain_body_is_the_fallback() {
        let html = Html::parse_document("<html><body><p>Just text</p></body></html>");
        assert_eq!(main_text(&html), "Just text");
    }

    #[test]
    fn long_text_is_truncated() {
        let body = "a".repeat(MAX_CHARS + 100);
        let html = Html::parse_document(&format!("<html><body><p>{body}</p></body></html>"));
        let text = main_text(&html);
        assert!(text.chars().count() <= MAX_CHARS + 1);
    }

    #[test]
    fn largest_article_wins_over_a_leading_advertisement() {
        let article = "本記事".repeat(50);
        let html = Html::parse_document(&format!(
            "<html><body><article><p>広告</p></article><article><p>{article}</p></article></body></html>"
        ));
        assert_eq!(main_text(&html), article);
    }

    #[test]
    fn script_style_template_and_noscript_are_excluded() {
        let html = Html::parse_document(
            "<html><body><article><p>本文</p><script>secret=1</script>\
             <style>.ad{color:red}</style><template><p>雛形</p></template>\
             <noscript>JSなし</noscript><p>続き</p></article></body></html>",
        );
        assert_eq!(main_text(&html), "本文\n続き");
    }

    #[test]
    fn body_fallback_also_excludes_scripts() {
        let html =
            Html::parse_document("<html><body><script>secret=1</script><p>本文</p></body></html>");
        assert_eq!(main_text(&html), "本文");
    }

    #[test]
    fn limit_applies_after_picking_the_largest_article() {
        let long = "x".repeat(40);
        let html = Html::parse_document(&format!(
            "<html><body><article><p>短い</p></article><article><p>{long}</p></article></body></html>"
        ));
        assert_eq!(main_text_limited(&html, 10), "xxxxxxxxxx…");
    }

    #[test]
    fn blocks_become_lines_and_inline_text_stays_on_one_line() {
        let html = Html::parse_document(
            "<html><body><article><h2>설치</h2><p>먼저 <b>tmux</b>를   설치한다.</p>\
             <ul><li>하나</li><li>둘<br>셋</li></ul>\
             <table><tr><td>키</td><td>값</td></tr><tr><td>a</td><td>1</td></tr></table>\
             </article></body></html>",
        );
        assert_eq!(
            main_text(&html),
            "설치\n먼저 tmux 를 설치한다.\n하나\n둘\n셋\n| 키 | 값 |\n| a | 1 |"
        );
    }

    #[test]
    fn preformatted_code_keeps_lines_and_indentation() {
        let html = Html::parse_document(
            "<html><body><article><p>Put this in <code>config.yaml</code>:</p>\
             <pre><code>\n<span class=\"k\">server</span>:\n  port: <span>8080</span>\n    \n  \
             host: 0.0.0.0   \n</code></pre><p>Then restart.</p></article></body></html>",
        );
        assert_eq!(
            main_text(&html),
            "Put this in config.yaml:\nserver:\n  port: 8080\n\n  host: 0.0.0.0\nThen restart."
        );
    }

    #[test]
    fn tables_keep_rows_columns_and_a_header_separator() {
        let html = Html::parse_document(
            "<html><body><article><table>\
             <thead><tr><th>Name</th><th>Default</th></tr></thead>\
             <tbody><tr><td><code>--port</code></td><td>29483</td></tr>\
             <tr><td>--bind</td><td>127.0.0.1</td></tr></tbody>\
             </table></article></body></html>",
        );
        assert_eq!(
            main_text(&html),
            "| Name | Default |\n| --- | --- |\n| --port | 29483 |\n| --bind | 127.0.0.1 |"
        );
    }

    #[test]
    fn table_cells_escape_pipes_and_stay_bounded() {
        let long = "x".repeat(400);
        let html = Html::parse_document(&format!(
            "<html><body><article><table><tr><td>a|b</td><td>{long}</td></tr></table></article></body></html>"
        ));
        let text = main_text(&html);
        assert!(text.contains("| a\\|b |"), "{text}");
        assert!(text.contains('…'), "a long cell is truncated: {text}");
        assert!(text.lines().next().unwrap().chars().count() < 250);
    }

    #[test]
    fn a_nested_table_does_not_repeat_its_rows() {
        let html = Html::parse_document(
            "<html><body><article><table><tr><td>outer<div><table><tr><td>inner</td></tr></table></div>\
             </td><td>second</td></tr></table></article></body></html>",
        );
        let text = main_text(&html);
        assert_eq!(text.matches("inner").count(), 1, "{text}");
        assert!(text.contains("outer"), "{text}");
        assert!(text.contains("second"), "{text}");
    }

    #[test]
    fn page_chrome_is_not_part_of_the_article_text() {
        let html = Html::parse_document(
            "<html><body>\
             <nav><a href=\"/\">Home</a><a href=\"/docs\">Docs</a></nav>\
             <p>The main paragraph.</p>\
             <footer>Copyright 2026 Example</footer>\
             <div hidden>hidden text</div>\
             <div aria-hidden=\"true\">decorative text</div>\
             <div role=\"navigation\">menu text</div>\
             </body></html>",
        );
        let text = main_text(&html);
        assert_eq!(text, "The main paragraph.");
    }

    #[test]
    fn hidden_pre_blocks_are_not_readable_text_or_markdown() {
        let html = Html::parse_document(
            "<html><body><main><p>Install:</p><pre hidden>pip install legacy-client</pre>\
             <pre>pip install current-client</pre></main></body></html>",
        );
        let text = main_text_limited(&html, MAX_CHARS);
        assert!(text.contains("pip install current-client"), "{text}");
        assert!(!text.contains("legacy-client"), "{text}");
        let markdown = main_markdown(&html, None, usize::MAX);
        assert!(
            markdown.contains("pip install current-client"),
            "{markdown}"
        );
        assert!(!markdown.contains("legacy-client"), "{markdown}");
    }

    #[test]
    fn containers_inside_hidden_sections_are_not_main_content() {
        let html = Html::parse_document(
            "<html><body><main>Current policy.</main><section hidden>\
             <article>Outdated policy: return the item within ninety days.</article>\
             </section></body></html>",
        );
        assert_eq!(main_text_limited(&html, MAX_CHARS), "Current policy.");
        assert_eq!(main_markdown(&html, None, usize::MAX), "Current policy.");
    }

    #[test]
    fn hidden_inline_elements_inside_pre_are_not_readable_text_or_markdown() {
        let html = Html::parse_document(
            "<html><body><main><pre>visible <span hidden>hidden-inline</span></pre></main></body></html>",
        );
        let text = main_text_limited(&html, MAX_CHARS);
        assert_eq!(text, "visible");
        let markdown = main_markdown(&html, None, usize::MAX);
        assert!(markdown.contains("visible"), "{markdown}");
        assert!(!markdown.contains("hidden-inline"), "{markdown}");
    }

    #[test]
    fn an_article_header_is_kept_even_though_page_chrome_is_not() {
        let html = Html::parse_document(
            "<html><body><nav>menu</nav><article><header><h1>Ownership</h1></header>\
             <p>Ownership is the core idea.</p><footer>tags: rust</footer></article>\
             <footer>site footer</footer></body></html>",
        );
        let text = main_text(&html);
        assert!(text.contains("Ownership"), "{text}");
        assert!(text.contains("Ownership is the core idea."), "{text}");
        assert!(!text.contains("menu"), "{text}");
        assert!(!text.contains("site footer"), "{text}");
    }

    #[test]
    fn a_footer_inside_a_quotation_is_attribution_not_page_chrome() {
        let html = Html::parse_document(
            "<html><body><article><figure><blockquote><p>Quoted.</p>\
             <footer>— A. Editor, <cite>Notes on Style</cite>, 1998</footer></blockquote></figure>\
             <footer>tags: rust</footer></article><footer>site footer</footer></body></html>",
        );
        let text = main_text(&html);
        assert!(text.contains("— A. Editor, Notes on Style, 1998"), "{text}");
        assert!(!text.contains("tags: rust"), "{text}");
        assert!(!text.contains("site footer"), "{text}");
    }

    #[test]
    fn named_advertising_consent_and_subscription_blocks_are_not_readable_text() {
        let html = Html::parse_document(
            "<html><body><article><p>Body</p>\
             <div class=\"ad-slot\">Buy the widget</div>\
             <aside class=\"newsletter-signup\">Subscribe weekly</aside>\
             <div id=\"cookie-banner\">We use cookies</div>\
             <div class=\"sponsor\">Sponsored by WidgetCo</div>\
             <div class=\"advice\">Advice stays.</div></article></body></html>",
        );
        let text = main_text(&html);
        assert!(text.contains("Body"), "{text}");
        assert!(text.contains("Advice stays."), "{text}");
        for dropped in [
            "Buy the widget",
            "Subscribe weekly",
            "We use cookies",
            "Sponsored by WidgetCo",
        ] {
            assert!(!text.contains(dropped), "{dropped} kept: {text}");
        }
    }

    #[test]
    fn documentation_sections_named_by_their_heading_survive_in_text_and_markdown() {
        let html = Html::parse_document(
            "<html><body class=\"ad-free\"><article>\
             <section id=\"cookie-objects\"><h2>Cookie Objects<a href=\"#cookie-objects\">¶</a></h2>\
             <p>BaseCookie docs.</p></section>\
             <section id=\"ad-hoc-parsing\"><header><h2>Ad <code>hoc</code> parsing</h2></header>\
             <p>Parsing docs.</p></section>\
             <div class=\"section\" id=\"consent-model\"><h2>Consent  model</h2><p>Model docs.</p></div>\
             <h3 id=\"subscribe-method\">Subscribe method</h3></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        for output in [main_text(&html), markdown] {
            for kept in [
                "Cookie Objects",
                "BaseCookie docs.",
                "Parsing docs.",
                "Model docs.",
                "Subscribe method",
            ] {
                assert!(output.contains(kept), "{kept} lost: {output}");
            }
        }
    }

    #[test]
    fn consent_banners_and_borrowed_headings_do_not_rescue_a_block() {
        let html = Html::parse_document(
            "<html><body><article><p>Body</p>\
             <div id=\"cookie-consent\"><p>Banner one</p></div>\
             <section id=\"cookie-consent\"><h2>Cookie Consent</h2><p>Banner two</p></section>\
             <section id=\"cookie-banner\"><h2>Cookie banner</h2><p>Banner three</p></section>\
             <section id=\"cookie-objects\"><p>Banner four</p>\
             <section><h2>Cookie Objects</h2></section></section>\
             <section id=\"cookie-law\"><h2>We value privacy</h2><p>Banner five</p></section>\
             <section id=\"cookie-jar\" class=\"cookie\"><h2>Cookie jar</h2><p>Banner six</p></section>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        for output in [main_text(&html), markdown] {
            assert!(output.contains("Body"), "{output}");
            assert!(!output.contains("Banner"), "{output}");
        }
    }

    #[test]
    fn footnote_references_and_their_notes_both_survive() {
        let html = Html::parse_document(
            "<html><body><article><p>A claim<sup><a href=\"#fn1\" id=\"r1\">[1]</a></sup>.</p>\
             <ol><li id=\"fn1\">The source.</li></ol></article></body></html>",
        );
        let text = main_text(&html);
        assert!(text.contains("A claim [1]."), "{text}");
        assert!(text.contains("The source."), "{text}");
        assert_eq!(text.matches("[1]").count(), 1, "{text}");
    }

    #[test]
    fn definition_lists_keep_terms_and_definitions_on_their_own_lines() {
        let html = Html::parse_document(
            "<html><body><article><dl><dt>port</dt><dd>The listening port.</dd>\
             <dt>bind</dt><dd>The listening address.</dd></dl></article></body></html>",
        );
        assert_eq!(
            main_text(&html),
            "port\nThe listening port.\nbind\nThe listening address."
        );
    }

    #[test]
    fn a_table_caption_is_kept_above_the_rows() {
        let html = Html::parse_document(
            "<html><body><article><table><caption>Table 1: Ports</caption>\
             <tr><th>Name</th><th>Port</th></tr><tr><td>http</td><td>29483</td></tr>\
             </table></article></body></html>",
        );
        assert_eq!(
            main_text(&html),
            "Table 1: Ports\n| Name | Port |\n| --- | --- |\n| http | 29483 |"
        );
    }

    #[test]
    fn wide_tables_are_cut_at_the_column_limit() {
        let cells = "<td>c</td>".repeat(40);
        let html = Html::parse_document(&format!(
            "<html><body><article><table><tr>{cells}</tr></table></article></body></html>"
        ));
        let text = main_text(&html);
        let columns = text.matches("| c ").count();
        assert_eq!(columns, 32, "columns are capped: {text}");
    }

    #[test]
    fn katex_markup_yields_the_formula_once() {
        let html = Html::parse_document(
            "<html><body><article><p>Euler:</p><span class=\"katex\">\
             <span class=\"katex-mathml\"><math><semantics><mrow><msup><mi>e</mi></msup></mrow>\
             <annotation encoding=\"application/x-tex\">e^{i\\pi}</annotation></semantics></math></span>\
             <span class=\"katex-html\" aria-hidden=\"true\"><span class=\"base\">\
             <span class=\"mord\">e</span><span class=\"mord\">i</span><span class=\"mord\">π</span>\
             </span></span></span></article></body></html>",
        );
        let text = main_text(&html);
        assert_eq!(
            text.matches("π").count(),
            0,
            "the visual copy is skipped: {text}"
        );
        assert!(text.contains("e^{i\\pi}"), "{text}");
    }

    #[test]
    fn mathml_keeps_the_annotation_instead_of_the_markup_text() {
        let html = Html::parse_document(
            "<html><body><article><math><semantics><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow>\
             <annotation encoding=\"application/x-tex\">a+b</annotation></semantics></math></article></body></html>",
        );
        assert_eq!(main_text(&html), "a+b");
    }

    #[test]
    fn mathjax_assistive_copy_is_not_repeated() {
        let html = Html::parse_document(
            "<html><body><article><mjx-container class=\"MathJax\"><mjx-math><mi>x</mi></mjx-math>\
             <mjx-assistive-mml><math><mi>x</mi></math></mjx-assistive-mml></mjx-container></article></body></html>",
        );
        assert_eq!(main_text(&html), "x");
    }

    #[test]
    fn preformatted_text_skips_scripts_and_honours_br() {
        let html = Html::parse_document(
            "<html><body><pre>a<br>  b<script>x=1</script>\r\nc</pre></body></html>",
        );
        assert_eq!(main_text(&html), "a\n  b\nc");
    }

    #[test]
    fn markdown_keeps_headings_links_lists_and_code() {
        let base = url::Url::parse("https://example.com/docs/").unwrap();
        let html = Html::parse_document(
            "<html><body><article>\
             <h1>Install</h1><p>See <a href=\"/guide\">the guide</a> first.</p>\
             <ul><li>one</li><li>two</li></ul>\
             <ol start=\"3\"><li>three</li></ol>\
             <pre><code>cargo add x</code></pre>\
             <p>Use <code>--flag</code> and <strong>run</strong> it.</p>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown,
            "# Install\n\nSee [the guide](https://example.com/guide) first.\n\n\
             - one\n- two\n\n3. three\n\n```\ncargo add x\n```\n\nUse `--flag` and **run** it.",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_nested_lists_indent_and_blockquotes_prefix() {
        let base = url::Url::parse("https://example.com/").unwrap();
        let html = Html::parse_document(
            "<html><body><article>\
             <ul><li>outer<ul><li>inner</li></ul></li></ul>\
             <blockquote><p>quoted</p><p>more</p></blockquote>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown, "- outer\n  - inner\n\n> quoted\n>\n> more",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_resolves_links_and_drops_javascript() {
        let base = url::Url::parse("https://example.com/a/").unwrap();
        let html = Html::parse_document(
            "<html><body><article><p>\
             <a href=\"b\">rel</a> <a href=\"https://other.net/x\">abs</a> \
             <a href=\"javascript:evil()\">bad</a> <a href=\"#frag\">frag</a>\
             </p></article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown,
            "[rel](https://example.com/a/b) [abs](https://other.net/x) \
             bad [frag](https://example.com/a/#frag)",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_escapes_markup_characters_in_text() {
        let html = Html::parse_document(
            "<html><body><article><p>1 * 2 = 3, [x] and a_b.</p>\
             <p><code>*literal*</code></p></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(
            markdown, "1 \\* 2 = 3, \\[x\\] and a\\_b.\n\n`*literal*`",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_empty_emphasis_and_dead_links_leave_no_markup() {
        let html = Html::parse_document(
            "<html><body><article><p>a<strong></strong>b \
             <a href=\"javascript:void(0)\"></a>c</p></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "ab c", "{markdown}");
    }

    #[test]
    fn markdown_tables_render_as_pipe_tables() {
        let html = Html::parse_document(
            "<html><body><article><table><tr><th>K</th><th>V</th></tr>\
             <tr><td>a</td><td>1</td></tr></table></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(
            markdown, "| K | V |\n| --- | --- |\n| a | 1 |",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_skips_chrome_and_scopes_the_article() {
        let base = url::Url::parse("https://example.com/").unwrap();
        let html = Html::parse_document(
            "<html><body><nav><a href=\"/menu\">menu</a></nav>\
             <article><h2>Body</h2><p>text</p></article>\
             <footer>copyright</footer></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(markdown, "## Body\n\ntext", "{markdown}");
    }

    #[test]
    fn markdown_truncates_at_a_line_boundary() {
        let line = "word ".repeat(40);
        let html = Html::parse_document(&format!(
            "<html><body><article><p>{line}</p><p>{line}</p><p>tail</p></article></body></html>"
        ));
        let markdown = main_markdown(&html, None, 210);
        assert!(markdown.ends_with('…'), "{markdown}");
        assert!(markdown.chars().count() <= 211);
        assert!(!markdown.ends_with("wor…"), "cut mid-line: {markdown}");
    }

    #[test]
    fn page_metadata_reads_title_description_canonical_and_lang() {
        let base = url::Url::parse("https://example.com/x/").unwrap();
        let html = Html::parse_document(
            "<html lang=\"ja\"><head>\
             <title>  Page  Title </title>\
             <meta name=\"description\" content=\"A summary.\">\
             <link rel=\"canonical\" href=\"../canon\">\
             </head><body><article><p>text</p></article></body></html>",
        );
        assert_eq!(page_title(&html).as_deref(), Some("Page Title"));
        assert_eq!(meta_description(&html).as_deref(), Some("A summary."));
        assert_eq!(
            canonical_url(&html, Some(&base)).as_deref(),
            Some("https://example.com/canon")
        );
        assert_eq!(page_language(&html).as_deref(), Some("ja"));
    }

    #[test]
    fn page_title_falls_back_to_og() {
        let html = Html::parse_document(
            "<html><head><title></title><meta property=\"og:title\" content=\"OG\">\
             <meta name=\"og:description\" content=\"desc\"></head><body></body></html>",
        );
        assert_eq!(page_title(&html).as_deref(), Some("OG"));
        assert_eq!(meta_description(&html).as_deref(), Some("desc"));
    }

    #[test]
    fn markdown_separates_inline_text_from_a_nested_block() {
        let html = Html::parse_document(
            "<html><body><article><div>intro<p>para</p>tail</div></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "intro\n\npara\n\ntail", "{markdown}");
    }

    #[test]
    fn markdown_drops_marks_and_anchors_crossing_a_block_boundary() {
        let base = url::Url::parse("https://example.com/").unwrap();
        // `<p>` inside `<strong>` is normalised away by the parser itself;
        // a `div` inside one is kept, which is where the crossing shows.
        let html = Html::parse_document(
            "<html><body><article>\
             <div>a<strong>x<div>inner</div>y</strong>z</div>\
             <div><a href=\"/u\">one<div>two</div></a>three</div>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown, "ax\n\ninner\n\nyz\n\none\n\ntwo\n\nthree",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_nests_lists_by_the_parent_marker_width() {
        let html = Html::parse_document(
            "<html><body><article>\
             <ol><li>a<ol><li>b</li></ol></li></ol>\
             <ol start=\"9\"><li>c<ul><li>d</li></ul></li></ol>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "1. a\n   1. b\n\n9. c\n   - d", "{markdown}");
    }

    #[test]
    fn markdown_exclamation_does_not_mint_an_image() {
        let base = url::Url::parse("https://example.com/").unwrap();
        let html = Html::parse_document(
            "<html><body><article><p>wow! <a href=\"/x\">link</a> wow!<a href=\"/y\">b</a></p></article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown, "wow\\! [link](https://example.com/x) wow\\![b](https://example.com/y)",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_keeps_the_marker_of_a_block_first_list_item() {
        let html = Html::parse_document(
            "<html><body><article><ul>\
             <li><pre>code</pre></li><li><h3>head</h3></li>\
             </ul></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "-\n```\ncode\n```\n- ### head", "{markdown}");
    }

    #[test]
    fn markdown_list_items_inside_a_quote_stay_in_the_list() {
        let html = Html::parse_document(
            "<html><body><article><blockquote><ul>\
             <li>one</li><li>two</li></ul></blockquote></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "> - one\n> - two", "{markdown}");
    }

    #[test]
    fn markdown_escapes_markdown_triggers_at_a_line_start() {
        let html = Html::parse_document(
            "<html><body><article>\
             <p>- not a bullet</p><p>3. not ordered</p>\
             <p>a<br>- also not</p><p># not a heading</p>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(
            markdown,
            "\\- not a bullet\n\n3\\. not ordered\n\na\n\\- also not\n\n\\# not a heading",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_headings_survive_the_line_start_escape() {
        // `#` mid-line is literal text — a heading's own `#` run is markup.
        let html = Html::parse_document(
            "<html><body><article><h2>#includes</h2><p>x</p></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "## #includes\n\nx", "{markdown}");
    }

    #[test]
    fn markdown_code_with_backticks_uses_a_longer_span() {
        let html = Html::parse_document(
            "<html><body><article>\
             <p>run <code>a`b</code> and <code>`c`</code></p>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "run ``a`b`` and `` `c` ``", "{markdown}");
    }

    #[test]
    fn markdown_pre_with_a_fence_line_gets_a_longer_fence() {
        let html = Html::parse_document(
            "<html><body><article><pre>before\n```\nafter</pre></article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "````\nbefore\n```\nafter\n````", "{markdown}");
    }

    #[test]
    fn markdown_links_and_images_escape_destinations_and_alt() {
        let base = url::Url::parse("https://example.com/").unwrap();
        let html = Html::parse_document(
            "<html><body><article><p>\
             <a href=\"/a_(b)\">paren</a>\
             <img src=\"/i.png\" alt=\"a [b] c\">\
             </p></article></body></html>",
        );
        let markdown = main_markdown(&html, Some(&base), usize::MAX);
        assert_eq!(
            markdown,
            "[paren](<https://example.com/a_(b)>)![a \\[b\\] c](https://example.com/i.png)",
            "{markdown}"
        );
    }

    #[test]
    fn markdown_math_escapes_tex_punctuation() {
        let html = Html::parse_document(
            "<html><body><article><p><math><mi>a</mi><mo>_</mo><msub><mi>b</mi></msub></math></p>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert!(markdown.contains("a\\_"), "unescaped markup: {markdown}");
    }

    #[test]
    fn markdown_ordered_list_honours_li_value() {
        let html = Html::parse_document(
            "<html><body><article><ol><li>a</li><li value=\"7\">b</li><li>c</li></ol>\
             </article></body></html>",
        );
        let markdown = main_markdown(&html, None, usize::MAX);
        assert_eq!(markdown, "1. a\n7. b\n8. c", "{markdown}");
    }

    #[test]
    fn document_base_prefers_the_declared_base_href() {
        let html = Html::parse_document(
            "<html><head><base href=\"https://cdn.example.org/docs/\"></head>\
             <body><p>x</p></body></html>",
        );
        let base = document_base(&html, "https://example.com/page").unwrap();
        assert_eq!(base.as_str(), "https://cdn.example.org/docs/");

        let relative =
            Html::parse_document("<html><head><base href=\"/static/\"></head><body></body></html>");
        let base = document_base(&relative, "https://example.com/page").unwrap();
        assert_eq!(base.as_str(), "https://example.com/static/");

        let plain = Html::parse_document("<html><body><p>x</p></body></html>");
        let base = document_base(&plain, "https://example.com/page").unwrap();
        assert_eq!(base.as_str(), "https://example.com/page");
    }

    #[test]
    fn markdown_resolves_links_against_base_href() {
        let html = Html::parse_document(
            "<html><head><base href=\"https://cdn.example.org/docs/\"></head>\
             <body><article><p><a href=\"a.html\">go</a></p></article></body></html>",
        );
        let base = document_base(&html, "https://example.com/page");
        let markdown = main_markdown(&html, base.as_ref(), usize::MAX);
        assert_eq!(
            markdown, "[go](https://cdn.example.org/docs/a.html)",
            "{markdown}"
        );
    }

    #[test]
    fn page_metadata_ignores_svg_titles_and_matches_rel_tokens() {
        let base = url::Url::parse("https://example.com/x/").unwrap();
        let html = Html::parse_document(
            "<html><head><title>Real Title</title>\
             <meta name=\"DESCRIPTION\" content=\"Upper\">\
             <link rel=\"Alternate Canonical\" href=\"./c\">\
             </head><body><svg><title>icon</title></svg></body></html>",
        );
        assert_eq!(page_title(&html).as_deref(), Some("Real Title"));
        assert_eq!(meta_description(&html).as_deref(), Some("Upper"));
        assert_eq!(
            canonical_url(&html, Some(&base)).as_deref(),
            Some("https://example.com/x/c")
        );
    }

    #[test]
    fn highlights_preserve_contradictory_numbers_in_ascii_and_cjk() {
        let en = "The API rate limit is 100 requests per minute.\n\n\
                  The API rate limit is 900 requests per minute.";
        let en_hits = extract_highlights(en, "api rate limit", 4, 200);
        assert_eq!(en_hits.len(), 2, "{en_hits:?}");
        assert!(en_hits.iter().any(|h| h.contains("100")));
        assert!(en_hits.iter().any(|h| h.contains("900")));

        let ja = "利用料金は月額100円です。\n\n利用料金は月額900円です。";
        let ja_hits = extract_highlights(ja, "利用料金 月額", 4, 200);
        assert_eq!(ja_hits.len(), 2, "{ja_hits:?}");
        assert!(ja_hits.iter().any(|h| h.contains("100円")));
        assert!(ja_hits.iter().any(|h| h.contains("900円")));

        let swapped = "Latency changed from 100 to 900 ms.\n\nLatency changed from 900 to 100 ms.";
        let swapped_hits = extract_highlights(swapped, "latency changed", 4, 200);
        assert_eq!(swapped_hits.len(), 2, "{swapped_hits:?}");

        let unicode_neg = "平均気温は\u{2212}10度でした。\n\n平均気温は10度でした。";
        let neg_hits = extract_highlights(unicode_neg, "平均気温", 4, 200);
        assert_eq!(neg_hits.len(), 2, "{neg_hits:?}");
    }

    #[test]
    fn highlights_ascii_prefilter_preserves_inflections_spellings_and_non_ascii() {
        let filler = "Unrelated boilerplate sentence without matching words.\n".repeat(40);
        let doc = format!(
            "{filler}\n\n\
             Each SQL query resolves dependencies cleanly.\n\n\
             Use cpp bindings for native speed.\n\n\
             TOKIO spawns lightweight tasks.\n\n\
             Café benchmark notes for tokio."
        );
        let hits = extract_highlights(&doc, "queries dependency c++ tokio", 6, 240);
        assert!(hits.iter().any(|h| h.contains("SQL query")), "{hits:?}");
        assert!(hits.iter().any(|h| h.contains("cpp bindings")), "{hits:?}");
        assert!(hits.iter().any(|h| h.contains("TOKIO spawns")), "{hits:?}");
        assert!(hits.iter().any(|h| h.contains("Café")), "{hits:?}");
    }
}
