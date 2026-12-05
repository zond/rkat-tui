//! An HTML page as Markdown, with no page able to overflow the stack.
//!
//! `htmd`'s walk of the parsed page recurses once per level of nesting
//! with no bound of its own: 3,000 nested `<div>` (15 kB of HTML)
//! overflowed tokio's 2 MiB blocking-thread stack and aborted the daemon
//! (`docs/evidence.md`, "A deeply nested page aborted the daemon"). So:
//!
//! 1. The page is parsed first by html5ever (the parser `htmd` uses, the
//!    same version, iterative) into [`DepthSink`], which keeps only each
//!    node's parent and depth. The parse is fed in chunks and stops as
//!    soon as a node lands deeper than [`MAX_NESTING`]: html5ever's own
//!    cost grows with the depth of its open elements (100,000 nested
//!    `<div>` take about 11 s), so a deep page also costs no more than a
//!    shallow one.
//! 2. A page that passes is parsed by `htmd` into its tree, whose depth is
//!    measured again, exactly and without recursion ([`tree_depth`]), on
//!    the tree `htmd` will walk.
//! 3. Only a tree within the bound is converted, on a thread of its own
//!    with a [`CONVERT_STACK`] stack: `htmd` takes about 1 to 2 KiB a
//!    level in a release build and 2 to 4 KiB in a debug one, so the
//!    stack holds the bound with room to spare at least ten times over.
//!
//! A page deeper than the bound comes back as its text, tags removed
//! ([`plain_text`]), with a line saying why it was not converted.

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell};

use html5ever::tendril::{StrTendril, TendrilSink as _};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeBuilderOpts, TreeSink};
use html5ever::{Attribute, LocalName, Namespace, ParseOpts, QualName};

/// The deepest nesting converted. Real pages stay well under a hundred
/// levels.
pub(crate) const MAX_NESTING: usize = 400;

/// The stack of the converting thread: [`MAX_NESTING`] levels at 160 KiB
/// each, ten times what a debug build takes a level.
pub(crate) const CONVERT_STACK: usize = 64 * 1024 * 1024;

/// How much of the page the depth parse takes before it looks whether to
/// stop.
const CHUNK_BYTES: usize = 16 * 1024;

/// The tags whose content the conversion leaves out, and so does the text
/// of a page too deep to convert.
pub(super) const SKIPPED: [&str; 10] = [
    "script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "embed", "head",
];

/// What became of a page.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Converted {
    /// The page as Markdown.
    Markdown(String),
    /// The page nests deeper than [`MAX_NESTING`]: its text, tags removed.
    TooDeep(String),
    /// The converter failed: the page as it came.
    Failed,
}

/// `html` as Markdown, on a thread of its own with a [`CONVERT_STACK`]
/// stack; the waiting is the caller's, off any runtime thread.
pub(super) async fn convert_off_thread(html: String) -> Converted {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("web_fetch-convert".into())
        .stack_size(CONVERT_STACK)
        .spawn(move || {
            let _ = tx.send(convert(&html));
        });
    match spawned {
        Ok(_) => rx.await.unwrap_or(Converted::Failed),
        Err(_) => Converted::Failed,
    }
}

/// `html` as Markdown, or as its text when it nests too deep. Call it on
/// a thread with a [`CONVERT_STACK`] stack.
pub(super) fn convert(html: &str) -> Converted {
    if nests_deeper_than(html, MAX_NESTING) {
        return Converted::TooDeep(plain_text(html));
    }
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(SKIPPED.to_vec())
        .build();
    let Ok(tree) = converter.html_to_tree(html) else {
        return Converted::Failed;
    };
    if tree_depth(&tree.root(), MAX_NESTING) > MAX_NESTING {
        return Converted::TooDeep(plain_text(html));
    }
    converter
        .convert(&tree)
        .map_or(Converted::Failed, Converted::Markdown)
}

/// Whether html5ever's tree of `html` has a node deeper than `bound`,
/// decided by a parse that stops once one is.
pub(super) fn nests_deeper_than(html: &str, bound: usize) -> bool {
    let too_deep = std::rc::Rc::new(Cell::new(false));
    let sink = DepthSink::new(bound, std::rc::Rc::clone(&too_deep));
    let mut parser = html5ever::parse_document(sink, parse_opts());
    let mut rest = html;
    while !rest.is_empty() {
        let mut cut = rest.len().min(CHUNK_BYTES);
        while !rest.is_char_boundary(cut) {
            cut += 1;
        }
        let (chunk, after) = rest.split_at(cut);
        parser.process(StrTendril::from_slice(chunk));
        if too_deep.get() {
            return true;
        }
        rest = after;
    }
    parser.finish();
    too_deep.get()
}

/// The options `htmd` parses with.
fn parse_opts() -> ParseOpts {
    ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: true,
            ..TreeBuilderOpts::default()
        },
        ..ParseOpts::default()
    }
}

/// The depth of the deepest node under `root` (`root` at 0), counted
/// without recursion; the count stops a level past `bound`.
pub(super) fn tree_depth(root: &htmd::node::Node<'_>, bound: usize) -> usize {
    let mut deepest = 0;
    let mut depth = 0;
    let mut next = root.first_child();
    if next.is_some() {
        depth = 1;
    }
    while let Some(node) = next {
        deepest = deepest.max(depth);
        if deepest > bound {
            return deepest;
        }
        if let Some(child) = node.first_child() {
            depth += 1;
            next = Some(child);
            continue;
        }
        // Up until a node with a next sibling, never above `root`.
        let mut at = node;
        next = None;
        loop {
            if let Some(sibling) = at.next_sibling() {
                next = Some(sibling);
                break;
            }
            if depth <= 1 {
                break;
            }
            let Some(parent) = at.parent() else { break };
            depth -= 1;
            at = parent;
        }
    }
    deepest
}

/// The text of `html`: tags, comments and the content of [`SKIPPED`]
/// elements removed, the common entities decoded, a line for each block
/// and no blank ones. One pass, no recursion.
pub(super) fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    while let Some(at) = rest.find(['<', '&']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('&') {
            let (decoded, used) = entity(rest);
            out.push_str(decoded);
            rest = &rest[used..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let tag = &rest[1..];
        let opens = tag.starts_with(|c: char| c.is_ascii_alphabetic());
        let markup = opens || tag.starts_with(['/', '!', '?']);
        if !markup {
            out.push('<');
            rest = tag;
            continue;
        }
        let Some(end) = rest.find('>') else {
            break;
        };
        let name: String = tag
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        rest = &rest[end + 1..];
        if opens && SKIPPED.contains(&name.as_str()) {
            // Up to the element's end tag, whatever its case.
            rest = rest
                .match_indices("</")
                .find(|(at, _)| {
                    rest.as_bytes()
                        .get(at + 2..at + 2 + name.len())
                        .is_some_and(|word| word.eq_ignore_ascii_case(name.as_bytes()))
                })
                .and_then(|(at, _)| rest[at..].find('>').map(|end| &rest[at + end + 1..]))
                .unwrap_or("");
        } else if !opens || is_block(&name) {
            out.push('\n');
        }
    }
    out.push_str(rest);
    out.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a tag named `name` starts a line of its own in the text.
fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "pre"
            | "section"
            | "article"
            | "table"
            | "ul"
            | "ol"
            | "blockquote"
    )
}

/// The entity `text` starts with, decoded, and how many bytes it took;
/// an unknown one is kept as it is.
fn entity(text: &str) -> (&'static str, usize) {
    for (name, decoded) in [
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&nbsp;", " "),
    ] {
        if text.starts_with(name) {
            return (decoded, name.len());
        }
    }
    ("&", 1)
}

/// A node of [`DepthSink`].
#[derive(Debug)]
struct DepthNode {
    /// The element's name (an empty one for other nodes).
    name: QualName,
    parent: Option<usize>,
    children: Vec<usize>,
    /// Levels below the document, as of when the node was placed.
    depth: usize,
    template: Option<usize>,
    mathml_point: bool,
}

/// A tree sink for html5ever that keeps each node's parent, children and
/// depth, nothing of the content, and notes when a node lands deeper than
/// its bound. A move of a subtree (the parser's adoption of misnested
/// tags) updates the moved nodes, not their descendants: the exact count
/// is [`tree_depth`]'s on `htmd`'s tree, this one only stops the parse.
#[derive(Debug)]
struct DepthSink {
    nodes: RefCell<Vec<DepthNode>>,
    bound: usize,
    too_deep: std::rc::Rc<Cell<bool>>,
    blank: QualName,
}

impl DepthSink {
    fn new(bound: usize, too_deep: std::rc::Rc<Cell<bool>>) -> Self {
        let blank = QualName::new(None, Namespace::from(""), LocalName::from(""));
        let document = DepthNode {
            name: blank.clone(),
            parent: None,
            children: Vec::new(),
            depth: 0,
            template: None,
            mathml_point: false,
        };
        Self {
            nodes: RefCell::new(vec![document]),
            bound,
            too_deep,
            blank,
        }
    }

    fn add(&self, name: QualName) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(DepthNode {
            name,
            parent: None,
            children: Vec::new(),
            depth: 0,
            template: None,
            mathml_point: false,
        });
        nodes.len() - 1
    }

    /// Note a node at `depth`.
    fn landed(&self, depth: usize) {
        if depth > self.bound {
            self.too_deep.set(true);
        }
    }

    fn depth_of(&self, node: usize) -> usize {
        self.nodes.borrow().get(node).map_or(0, |n| n.depth)
    }

    fn detach(nodes: &mut [DepthNode], node: usize) {
        let Some(parent) = nodes.get(node).and_then(|n| n.parent) else {
            return;
        };
        if let Some(siblings) = nodes.get_mut(parent).map(|p| &mut p.children)
            && let Some(at) = siblings.iter().rposition(|&c| c == node)
        {
            siblings.remove(at);
        }
        if let Some(n) = nodes.get_mut(node) {
            n.parent = None;
        }
    }

    /// Place `child` under `parent`, before `before` when given.
    fn place(&self, parent: usize, child: usize, before: Option<usize>) {
        let depth = self.depth_of(parent) + 1;
        {
            let mut nodes = self.nodes.borrow_mut();
            Self::detach(&mut nodes, child);
            if let Some(siblings) = nodes.get_mut(parent).map(|p| &mut p.children) {
                let at = before
                    .and_then(|b| siblings.iter().position(|&c| c == b))
                    .unwrap_or(siblings.len());
                siblings.insert(at, child);
            }
            if let Some(n) = nodes.get_mut(child) {
                n.parent = Some(parent);
                n.depth = depth;
            }
        }
        self.landed(depth);
    }
}

impl TreeSink for DepthSink {
    type Handle = usize;
    type Output = ();
    type ElemName<'a> = Ref<'a, QualName>;

    fn finish(self) -> Self::Output {}

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> usize {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a usize) -> Ref<'a, QualName> {
        // Every handle is an index this sink gave out; the document (never
        // removed) stands in for one that is not.
        Ref::map(self.nodes.borrow(), |nodes| {
            &nodes.get(*target).unwrap_or(&nodes[0]).name
        })
    }

    fn create_element(&self, name: QualName, _attrs: Vec<Attribute>, flags: ElementFlags) -> usize {
        let node = self.add(name);
        let template = flags.template.then(|| self.add(self.blank.clone()));
        if let Some(n) = self.nodes.borrow_mut().get_mut(node) {
            n.template = template;
            n.mathml_point = flags.mathml_annotation_xml_integration_point;
        }
        node
    }

    fn create_comment(&self, _text: StrTendril) -> usize {
        self.add(self.blank.clone())
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> usize {
        self.add(self.blank.clone())
    }

    fn append(&self, parent: &usize, child: NodeOrText<usize>) {
        match child {
            NodeOrText::AppendNode(node) => self.place(*parent, node, None),
            NodeOrText::AppendText(_) => self.landed(self.depth_of(*parent) + 1),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &usize,
        prev_element: &usize,
        child: NodeOrText<usize>,
    ) {
        let has_parent = self
            .nodes
            .borrow()
            .get(*element)
            .is_some_and(|n| n.parent.is_some());
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public: StrTendril,
        _system: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &usize) -> usize {
        self.nodes
            .borrow()
            .get(*target)
            .and_then(|n| n.template)
            .unwrap_or(*target)
    }

    fn same_node(&self, x: &usize, y: &usize) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &usize, new_node: NodeOrText<usize>) {
        let parent = self.nodes.borrow().get(*sibling).and_then(|n| n.parent);
        let Some(parent) = parent else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(node) => self.place(parent, node, Some(*sibling)),
            NodeOrText::AppendText(_) => self.landed(self.depth_of(parent) + 1),
        }
    }

    fn add_attrs_if_missing(&self, _target: &usize, _attrs: Vec<Attribute>) {}

    fn remove_from_parent(&self, target: &usize) {
        Self::detach(&mut self.nodes.borrow_mut(), *target);
    }

    fn reparent_children(&self, node: &usize, new_parent: &usize) {
        let children = self
            .nodes
            .borrow_mut()
            .get_mut(*node)
            .map(|n| std::mem::take(&mut n.children))
            .unwrap_or_default();
        let depth = self.depth_of(*new_parent) + 1;
        {
            let mut nodes = self.nodes.borrow_mut();
            for &child in &children {
                if let Some(c) = nodes.get_mut(child) {
                    c.parent = Some(*new_parent);
                    c.depth = depth;
                }
            }
            if let Some(p) = nodes.get_mut(*new_parent) {
                p.children.extend(children);
            }
        }
        self.landed(depth);
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &usize) -> bool {
        self.nodes
            .borrow()
            .get(*handle)
            .is_some_and(|n| n.mathml_point)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn nested(tag: &str, depth: usize) -> String {
        format!(
            "<html><body>{}deep text{}</body></html>",
            format!("<{tag}>").repeat(depth),
            format!("</{tag}>").repeat(depth)
        )
    }

    /// `<html>`, `<body>` and the text add three levels to the tags'.
    const FRAME: usize = 3;

    /// The review's probe: 3,000 nested `<div>` aborted a 2 MiB stack.
    /// 100,000 come back as text, on a stack of a quarter of that, and
    /// quickly: the depth parse stops at the bound.
    #[test]
    fn a_page_nested_100_000_deep_comes_back_as_its_text() {
        let html = nested("div", 100_000);
        let started = std::time::Instant::now();
        let outcome = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || convert(&html))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(outcome, Converted::TooDeep("deep text".into()));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    /// Interleaved stray end tags do not hide the nesting, and neither do
    /// misnested formatting tags.
    #[test]
    fn the_depth_is_the_parser_s_not_the_tags() {
        let stray = format!("<body>{}x", "<div></span>".repeat(MAX_NESTING + 10));
        assert!(nests_deeper_than(&stray, MAX_NESTING));
        let object = format!("<body>{}x", "<div><object></div>".repeat(MAX_NESTING));
        assert!(nests_deeper_than(&object, MAX_NESTING));
        let siblings = format!("<body>{}", "<div>x</div>".repeat(10_000));
        assert!(!nests_deeper_than(&siblings, MAX_NESTING));
        let paragraphs = format!("<body>{}", "<p>x".repeat(10_000));
        assert!(!nests_deeper_than(&paragraphs, MAX_NESTING));
    }

    /// A page just under the bound converts (on the converting thread's
    /// stack); one just over does not, by either measure.
    #[test]
    fn a_page_just_under_the_bound_converts() {
        for tag in ["div", "blockquote", "ul", "span"] {
            let under = nested(tag, MAX_NESTING - FRAME);
            let over = nested(tag, MAX_NESTING - FRAME + 1);
            let (under_out, over_out) = std::thread::Builder::new()
                .stack_size(CONVERT_STACK)
                .spawn(move || (convert(&under), convert(&over)))
                .unwrap()
                .join()
                .unwrap();
            let Converted::Markdown(markdown) = under_out else {
                panic!("{tag}: {under_out:?}");
            };
            assert!(markdown.contains("deep text"), "{tag}: {markdown}");
            assert_eq!(over_out, Converted::TooDeep("deep text".into()), "{tag}");
        }
        let html = nested("div", 50);
        let converter = htmd::HtmlToMarkdown::new();
        let tree = converter.html_to_tree(&html).unwrap();
        assert_eq!(tree_depth(&tree.root(), MAX_NESTING), 50 + FRAME);
        assert!(!nests_deeper_than(&html, 50 + FRAME));
        assert!(nests_deeper_than(&html, 50 + FRAME - 1));
    }

    #[test]
    fn the_text_leaves_out_tags_comments_and_scripts() {
        let html = "<html><head><title>T</title></head><body><h1>Title</h1><!-- note --><p>A &amp; B &lt;c&gt;</p><SCRIPT>alert(1)</script><p>x < y</p></body></html>";
        assert_eq!(plain_text(html), "Title\nA & B <c>\nx < y");
    }
}
