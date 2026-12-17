//! Brace-syntax virtual filesystem DSL parser & formatter.
//!
//! Example:
//! ```text
//! 待整理 {
//!     "Interstellar (2014).mkv"
//!     "Inception (2010).mp4"
//! }
//! movies {
//!     "Interstellar (2014)" { movie.mkv, poster.jpg, movie.nfo }
//!     "Inception (2010)"    { movie.mp4, poster.jpg }
//! }
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    Dir { children: Vec<Node> },
    File {
        #[serde(default)]
        explicit_id: Option<String>,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        target_url: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub kind: NodeKind,
}

impl Node {
    pub fn dir(name: impl Into<String>, children: Vec<Node>) -> Self {
        Self {
            name: name.into(),
            kind: NodeKind::Dir { children },
        }
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { .. })
    }

    pub fn children_mut(&mut self) -> Option<&mut Vec<Node>> {
        match &mut self.kind {
            NodeKind::Dir { children } => Some(children),
            NodeKind::File { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Quoted(String),
    LBrace,
    RBrace,
    Comma,
    Arrow,
    Attr(String, String),
}

pub fn parse_tree(input: &str) -> Result<Vec<Node>, String> {
    let tokens = tokenize(input)?;
    let mut pos = 0;
    let nodes = parse_list(&tokens, &mut pos, false)?;
    if pos != tokens.len() {
        return Err(format!("unexpected trailing token at index {pos}"));
    }
    Ok(nodes)
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let mut line = 1usize;

    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        if ch == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        // Comments: `# ...` or `// ...`
        if ch == '#' || (ch == '/' && input[i..].starts_with("//")) {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == '{' {
            out.push(Token::LBrace);
            i += 1;
            continue;
        }
        if ch == '}' {
            out.push(Token::RBrace);
            i += 1;
            continue;
        }
        if ch == ',' {
            out.push(Token::Comma);
            i += 1;
            continue;
        }
        if ch == '-' && input[i..].starts_with("->") {
            out.push(Token::Arrow);
            i += 2;
            continue;
        }
        if ch == '@' {
            i += 1;
            let start = i;
            while i < bytes.len() {
                let c = input[i..].chars().next().unwrap();
                if c.is_whitespace() || matches!(c, '{' | '}' | ',') {
                    break;
                }
                i += c.len_utf8();
            }
            let raw = &input[start..i];
            let Some((k, v)) = raw.split_once('=') else {
                return Err(format!("line {line}: expected @key=value, found '@{raw}'"));
            };
            out.push(Token::Attr(k.to_owned(), v.to_owned()));
            continue;
        }
        if ch == '"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let c = input[i..].chars().next().unwrap();
                i += c.len_utf8();
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    let Some(next) = input[i..].chars().next() else {
                        return Err(format!("line {line}: unterminated escape in string"));
                    };
                    i += next.len_utf8();
                    match next {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        other => s.push(other),
                    }
                } else {
                    if c == '\n' {
                        line += 1;
                    }
                    s.push(c);
                }
            }
            if !closed {
                return Err(format!("line {line}: unterminated quoted string"));
            }
            out.push(Token::Quoted(s));
            continue;
        }

        // Bare identifier / filename / URL
        let start = i;
        while i < bytes.len() {
            let c = input[i..].chars().next().unwrap();
            if c.is_whitespace()
                || matches!(c, '{' | '}' | ',' | '"')
                || (c == '-' && input[i..].starts_with("->"))
                || (c == '/' && input[i..].starts_with("//") && !input[start..i].ends_with(':'))
            {
                break;
            }
            i += c.len_utf8();
        }
        let raw = &input[start..i];
        if raw.is_empty() {
            return Err(format!("line {line}: unexpected character '{ch}'"));
        }
        out.push(Token::Ident(raw.to_owned()));
    }

    Ok(out)
}

fn parse_list(tokens: &[Token], pos: &mut usize, stop_at_rbrace: bool) -> Result<Vec<Node>, String> {
    let mut nodes = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            Token::Comma => {
                *pos += 1;
                continue;
            }
            Token::RBrace => {
                if stop_at_rbrace {
                    return Ok(nodes);
                }
                return Err("unexpected '}'".to_owned());
            }
            Token::Ident(name) | Token::Quoted(name) => {
                let name = name.clone();
                if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
                    return Err(format!("invalid entry name: {name:?}"));
                }
                *pos += 1;

                if matches!(tokens.get(*pos), Some(Token::LBrace)) {
                    *pos += 1; // consume '{'
                    let children = parse_list(tokens, pos, true)?;
                    if !matches!(tokens.get(*pos), Some(Token::RBrace)) {
                        return Err(format!("missing closing '}}' for directory {name:?}"));
                    }
                    *pos += 1; // consume '}'
                    nodes.push(Node {
                        name,
                        kind: NodeKind::Dir { children },
                    });
                } else {
                    let mut explicit_id = None;
                    let mut size = None;
                    let mut target_url = None;
                    loop {
                        match tokens.get(*pos) {
                            Some(Token::Attr(k, v)) => {
                                match k.as_str() {
                                    "id" => explicit_id = Some(v.clone()),
                                    "size" => {
                                        size = Some(v.parse::<u64>().map_err(|_| {
                                            format!("invalid @size value {v:?} on {name:?}")
                                        })?);
                                    }
                                    _ => {}
                                }
                                *pos += 1;
                            }
                            Some(Token::Arrow) => {
                                *pos += 1;
                                match tokens.get(*pos) {
                                    Some(Token::Ident(u) | Token::Quoted(u)) => {
                                        target_url = Some(u.clone());
                                        *pos += 1;
                                    }
                                    _ => {
                                        return Err(format!(
                                            "expected URL after '->' on {name:?}"
                                        ));
                                    }
                                }
                            }
                            _ => break,
                        }
                    }
                    nodes.push(Node {
                        name,
                        kind: NodeKind::File {
                            explicit_id,
                            size,
                            target_url,
                        },
                    });
                }
            }
            other => {
                return Err(format!("unexpected token {other:?} at index {}", *pos));
            }
        }
    }
    if stop_at_rbrace {
        return Err("unexpected end of file: missing '}'".to_owned());
    }
    Ok(nodes)
}

pub fn format_tree(nodes: &[Node]) -> String {
    let mut out = String::new();
    for (idx, node) in nodes.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        format_node(node, 0, &mut out);
    }
    out
}

fn format_node(node: &Node, depth: usize, out: &mut String) {
    let indent = "    ".repeat(depth);
    let display_name = format_name(&node.name);
    match &node.kind {
        NodeKind::Dir { children } => {
            if children.is_empty() {
                out.push_str(&format!("{indent}{display_name} {{ }}\n"));
            } else if depth > 0 && can_inline_dir(children) {
                let items: Vec<String> = children.iter().map(format_file_inline).collect();
                out.push_str(&format!(
                    "{indent}{display_name} {{ {} }}\n",
                    items.join(", ")
                ));
            } else {
                out.push_str(&format!("{indent}{display_name} {{\n"));
                for child in children {
                    format_node(child, depth + 1, out);
                }
                out.push_str(&format!("{indent}}}\n"));
            }
        }
        NodeKind::File { .. } => {
            out.push_str(&format!("{indent}{}\n", format_file_inline(node)));
        }
    }
}

fn can_inline_dir(children: &[Node]) -> bool {
    if children.is_empty() || children.len() > 3 {
        return false;
    }
    children.iter().all(|c| {
        matches!(
            &c.kind,
            NodeKind::File {
                explicit_id: None,
                size: None,
                target_url: None,
            }
        )
    })
}

fn format_file_inline(node: &Node) -> String {
    let mut s = format_name(&node.name);
    if let NodeKind::File {
        explicit_id,
        size,
        target_url,
    } = &node.kind
    {
        if let Some(id) = explicit_id {
            s.push_str(&format!(" @id={id}"));
        }
        if let Some(sz) = size {
            s.push_str(&format!(" @size={sz}"));
        }
        if let Some(url) = target_url {
            s.push_str(&format!(" -> {url}"));
        }
    }
    s
}

fn format_name(name: &str) -> String {
    let needs_quotes = name.is_empty()
        || name.chars().any(|c| {
            c.is_whitespace() || matches!(c, '"' | '{' | '}' | ',' | '#' | '@' | '\\' | '/')
        })
        || name.contains("->");
    if !needs_quotes {
        return name.to_owned();
    }
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}
