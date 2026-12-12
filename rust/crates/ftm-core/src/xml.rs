//! A small, read-only XML element tree: just enough to read package manifests.
//!
//! Safe by construction (no pointers, bounded depth, no entity expansion beyond the five
//! predefined entities and numeric references), which matters because it runs elevated on
//! files written by arbitrary packages. Anything it cannot parse yields `None`.

const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    /// Local name, without any namespace prefix.
    pub name: String,
    /// (local name, value) pairs.
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Element>,
    /// Concatenated character data directly inside this element.
    pub text: String,
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|child| child.name == name)
    }
}

/// Decodes a document's bytes, honouring a UTF-8 or UTF-16 byte-order mark.
pub fn decode(bytes: &[u8]) -> String {
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>()),
        [0xFE, 0xFF, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Parses a document and returns its root element.
pub fn parse(text: &str) -> Option<Element> {
    let mut parser = Parser { text, position: 0 };
    let mut stack: Vec<Element> = Vec::new();

    loop {
        parser.skip_until_markup(stack.last_mut())?;
        if parser.at_end() {
            return None; // ran out of input before the root closed
        }

        if parser.eat("<?") {
            parser.skip_past("?>")?;
        } else if parser.eat("<!--") {
            parser.skip_past("-->")?;
        } else if parser.eat("<![CDATA[") {
            let data = parser.take_until("]]>")?;
            if let Some(open) = stack.last_mut() {
                open.text.push_str(data);
            }
        } else if parser.eat("<!") {
            parser.skip_declaration()?;
        } else if parser.eat("</") {
            let name = parser.take_name()?;
            parser.skip_whitespace();
            if !parser.eat(">") {
                return None;
            }

            let closed = stack.pop()?;
            if closed.name != local_name(name) {
                return None;
            }
            match stack.last_mut() {
                Some(parent) => parent.children.push(closed),
                None => return Some(closed),
            }
        } else if parser.eat("<") {
            let (element, self_closing) = parser.take_start_tag()?;
            if self_closing {
                match stack.last_mut() {
                    Some(parent) => parent.children.push(element),
                    None => return Some(element),
                }
            } else {
                if stack.len() >= MAX_DEPTH {
                    return None;
                }
                stack.push(element);
            }
        } else {
            return None;
        }
    }
}

fn local_name(qualified: &str) -> &str {
    qualified.rsplit(':').next().unwrap_or(qualified)
}

struct Parser<'a> {
    text: &'a str,
    position: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.position..]
    }

    fn at_end(&self) -> bool {
        self.position >= self.text.len()
    }

    fn eat(&mut self, token: &str) -> bool {
        if self.rest().starts_with(token) {
            self.position += token.len();
            true
        } else {
            false
        }
    }

    fn skip_whitespace(&mut self) {
        let rest = self.rest();
        self.position += rest.len() - rest.trim_start().len();
    }

    fn skip_past(&mut self, token: &str) -> Option<()> {
        self.take_until(token).map(|_| ())
    }

    /// Returns the text before `token` and moves past the token.
    fn take_until(&mut self, token: &str) -> Option<&'a str> {
        let rest = self.rest();
        let end = rest.find(token)?;
        self.position += end + token.len();
        Some(&rest[..end])
    }

    /// Consumes character data up to the next `<`, appending it to the open element.
    fn skip_until_markup(&mut self, open: Option<&mut Element>) -> Option<()> {
        let rest = self.rest();
        let end = rest.find('<').unwrap_or(rest.len());
        if let Some(open) = open {
            if !rest[..end].trim().is_empty() {
                open.text.push_str(&unescape(&rest[..end])?);
            }
        }
        self.position += end;
        Some(())
    }

    // <!DOCTYPE ...> may contain a bracketed internal subset.
    fn skip_declaration(&mut self) -> Option<()> {
        let mut depth = 0usize;
        for (index, c) in self.rest().char_indices() {
            match c {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                '>' if depth == 0 => {
                    self.position += index + 1;
                    return Some(());
                }
                _ => {}
            }
        }
        None
    }

    fn take_name(&mut self) -> Option<&'a str> {
        let rest = self.rest();
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '>' | '/' | '=')).unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        self.position += end;
        Some(&rest[..end])
    }

    fn take_start_tag(&mut self) -> Option<(Element, bool)> {
        let mut element = Element { name: local_name(self.take_name()?).to_string(), ..Element::default() };
        loop {
            self.skip_whitespace();
            if self.eat("/>") {
                return Some((element, true));
            }
            if self.eat(">") {
                return Some((element, false));
            }

            let name = self.take_name()?;
            self.skip_whitespace();
            if !self.eat("=") {
                return None;
            }
            self.skip_whitespace();
            let quote = self.rest().chars().next().filter(|c| matches!(c, '"' | '\''))?;
            self.position += 1;
            let value = self.take_until(if quote == '"' { "\"" } else { "'" })?;
            // Namespace declarations are not attributes of interest.
            if name != "xmlns" && !name.starts_with("xmlns:") {
                element.attributes.push((local_name(name).to_string(), unescape(value)?));
            }
        }
    }
}

fn unescape(text: &str) -> Option<String> {
    if !text.contains('&') {
        return Some(text.to_string());
    }

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let end = rest[start..].find(';')? + start;
        let entity = &rest[start + 1..end];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let code = match entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => entity.strip_prefix('#')?.parse::<u32>().ok()?,
                };
                out.push(char::from_u32(code)?);
            }
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- a packaged app -->
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap5="http://schemas.microsoft.com/appx/manifest/uap/windows10/5" IgnorableNamespaces="uap5">
  <Identity Name="Contoso.App" Publisher="CN=Contoso" Version="1.2.3.0" />
  <Properties>
    <DisplayName>ms-resource:AppName</DisplayName>
    <PublisherDisplayName>Contoso &amp; Sons</PublisherDisplayName>
  </Properties>
  <Applications>
    <Application Id="App" Executable="bin/App.exe" EntryPoint="Windows.FullTrustApplication">
      <Extensions>
        <uap5:Extension Category="windows.startupTask" Executable='helper\Start.exe'>
          <uap5:StartupTask TaskId="ContosoStartup" Enabled="true" DisplayName="Contoso &quot;Helper&quot;" />
        </uap5:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;

    #[test]
    fn parses_a_package_manifest() {
        let package = parse(MANIFEST).expect("root");
        assert_eq!(package.name, "Package");
        assert_eq!(package.attribute("IgnorableNamespaces"), Some("uap5"));
        assert_eq!(package.child("Identity").and_then(|identity| identity.attribute("Name")), Some("Contoso.App"));
        let properties = package.child("Properties").expect("properties");
        assert_eq!(properties.child("DisplayName").map(|name| name.text.as_str()), Some("ms-resource:AppName"));
        assert_eq!(properties.child("PublisherDisplayName").map(|name| name.text.as_str()), Some("Contoso & Sons"));

        let application = &package.child("Applications").expect("applications").children[0];
        assert_eq!(application.attribute("Executable"), Some("bin/App.exe"));
        let extension = &application.child("Extensions").expect("extensions").children[0];
        assert_eq!(extension.name, "Extension");
        assert_eq!(extension.attribute("Executable"), Some("helper\\Start.exe"));
        let task = extension.child("StartupTask").expect("task");
        assert_eq!(task.attribute("TaskId"), Some("ContosoStartup"));
        assert_eq!(task.attribute("DisplayName"), Some("Contoso \"Helper\""));
    }

    #[test]
    fn handles_cdata_doctype_and_numeric_references() {
        let root = parse("<!DOCTYPE a [ <!ENTITY x 'y'> ]><a b='&#65;&#x42;'><![CDATA[1 < 2]]> and &#8364;</a>").expect("root");
        assert_eq!(root.attribute("b"), Some("AB"));
        assert_eq!(root.text, "1 < 2 and €");
        assert_eq!(parse("<solo/>").map(|root| root.name), Some("solo".to_string()));
    }

    #[test]
    fn rejects_malformed_documents_without_panicking() {
        for bad in ["", "<a>", "<a></b>", "<a b></a>", "<a b=1></a>", "<a b='x></a>", "text only", "<a>&bogus;</a>", "</a>", "<a><b></a></b>", "<", "<a", "<a/"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
        // Every prefix of a valid document must fail cleanly, never panic.
        for end in 0..MANIFEST.len() {
            if MANIFEST.is_char_boundary(end) {
                let _ = parse(&MANIFEST[..end]);
            }
        }
        let deep = "<a>".repeat(MAX_DEPTH + 5);
        assert_eq!(parse(&deep), None);
    }

    #[test]
    fn decodes_byte_order_marks() {
        assert_eq!(decode(&[0xEF, 0xBB, 0xBF, b'<', b'a', b'/', b'>']), "<a/>");
        assert_eq!(decode(&[0xFF, 0xFE, b'<', 0, b'a', 0, b'/', 0, b'>', 0]), "<a/>");
        assert_eq!(decode(&[0xFE, 0xFF, 0, b'<', 0, b'a', 0, b'/', 0, b'>']), "<a/>");
        assert_eq!(decode(b"<a/>"), "<a/>");
    }
}
