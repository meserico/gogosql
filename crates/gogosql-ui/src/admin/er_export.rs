//! Text exports of the ER diagram: Mermaid, PlantUML, Graphviz DOT and a
//! draw.io (diagrams.net) file keeping the boxes where the user put them, plus the saved layout
//! file (positions, colours, notes) that "Open layout" reads back.

use crate::documents::er_diagram::{ErTable, Relation};
use crate::theme::{PRINT as P, css};
use serde::{Deserialize, Serialize};

/// The text formats the diagram exports to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Mermaid,
    PlantUml,
    Dot,
    DrawIo,
}

impl TextFormat {
    pub const ALL: [TextFormat; 4] = [Self::Mermaid, Self::PlantUml, Self::Dot, Self::DrawIo];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mermaid => "Mermaid",
            Self::PlantUml => "PlantUML",
            Self::Dot => "Graphviz DOT",
            Self::DrawIo => "draw.io",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mermaid => "mmd",
            Self::PlantUml => "puml",
            Self::Dot => "dot",
            Self::DrawIo => "drawio",
        }
    }

    pub fn render(self, tables: &[ErTable], relations: &[Relation]) -> String {
        match self {
            Self::Mermaid => mermaid(tables, relations),
            Self::PlantUml => plantuml(tables, relations),
            Self::Dot => dot(tables, relations),
            Self::DrawIo => drawio(tables, relations),
        }
    }
}

fn ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn type_word(s: &str) -> String {
    let w: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if w.is_empty() { "unknown".into() } else { w }
}

use gogosql_transfer::formats::html::escape_html as xml;

/// Whether the foreign key's columns are nullable (an optional relation) — the "zero or one"
/// end of Crow's foot.
fn optional(tables: &[ErTable], r: &Relation) -> bool {
    let from = &tables[r.from].definition;
    r.pairs.iter().any(|(c, _)| {
        from.columns
            .iter()
            .any(|x| x.name.eq_ignore_ascii_case(c) && x.is_nullable)
    })
}

fn mermaid(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from("erDiagram\n");
    for t in tables {
        let d = &t.definition;
        s.push_str(&format!("    {} {{\n", ident(&d.name)));
        let fk: Vec<&str> = d
            .foreign_keys
            .iter()
            .flat_map(|f| f.columns.iter().map(String::as_str))
            .collect();
        for c in &d.columns {
            let mut keys = Vec::new();
            if c.is_primary_key {
                keys.push("PK");
            }
            if fk.iter().any(|f| f.eq_ignore_ascii_case(&c.name)) {
                keys.push("FK");
            }
            s.push_str(&format!(
                "        {} {}{}\n",
                type_word(&c.type_name),
                ident(&c.name),
                if keys.is_empty() {
                    String::new()
                } else {
                    format!(" {}", keys.join(","))
                }
            ));
        }
        s.push_str("    }\n");
    }
    for r in relations {
        let left = if optional(tables, r) { "|o" } else { "||" };
        s.push_str(&format!(
            "    {} {left}--o{{ {} : \"{}\"\n",
            ident(&tables[r.to].definition.name),
            ident(&tables[r.from].definition.name),
            r.name.replace('"', "'")
        ));
    }
    s
}

/// A name as PlantUML text: line breaks become spaces, and the quote and braces that would end
/// the entity's string or block are written as Unicode escapes, so any name gives a valid file.
fn puml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' | '{' | '}' => out.push_str(&format!("<U+{:04X}>", c as u32)),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn plantuml(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from("@startuml\nhide circle\nskinparam linetype ortho\n\n");
    for t in tables {
        let d = &t.definition;
        s.push_str(&format!(
            "entity \"{}\" as {} {{\n",
            puml(&d.name),
            ident(&d.name)
        ));
        let (keys, rest): (Vec<_>, Vec<_>) = d.columns.iter().partition(|c| c.is_primary_key);
        for c in &keys {
            s.push_str(&format!("  * {} : {}\n", puml(&c.name), puml(&c.type_name)));
        }
        if !keys.is_empty() {
            s.push_str("  --\n");
        }
        for c in rest {
            s.push_str(&format!(
                "  {}{} : {}\n",
                if c.is_nullable { "" } else { "* " },
                puml(&c.name),
                puml(&c.type_name)
            ));
        }
        s.push_str("}\n\n");
    }
    for r in relations {
        let left = if optional(tables, r) { "|o" } else { "||" };
        s.push_str(&format!(
            "{} {left}--o{{ {}\n",
            ident(&tables[r.to].definition.name),
            ident(&tables[r.from].definition.name)
        ));
    }
    s.push_str("@enduml\n");
    s
}

fn dot(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut s = String::from(
        "digraph er {\n  graph [rankdir=LR];\n  node [shape=plaintext, fontname=\"Helvetica\"];\n",
    );
    for t in tables {
        let d = &t.definition;
        s.push_str(&format!(
            "  {} [label=<<table border=\"0\" cellborder=\"1\" cellspacing=\"0\"><tr><td bgcolor=\"{}\"><b>{}</b></td></tr>",
            ident(&d.name),
            css(P.header),
            xml(&d.name)
        ));
        for c in &d.columns {
            s.push_str(&format!(
                "<tr><td align=\"left\" port=\"{}\">{}{} : {}</td></tr>",
                ident(&c.name),
                if c.is_primary_key { "🔑 " } else { "" },
                xml(&c.name),
                xml(&c.type_name)
            ));
        }
        s.push_str("</table>>];\n");
    }
    for r in relations {
        for (from, to) in &r.pairs {
            s.push_str(&format!(
                "  {}:{} -> {}:{} [arrowhead=tee, arrowtail=crow, dir=both];\n",
                ident(&tables[r.from].definition.name),
                ident(from),
                ident(&tables[r.to].definition.name),
                ident(to)
            ));
        }
    }
    s.push_str("}\n");
    s
}

fn drawio(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut cells = String::new();
    for (i, t) in tables.iter().enumerate() {
        let d = &t.definition;
        let size = t.size();
        cells.push_str(&format!(
            "<mxCell id=\"t{i}\" value=\"{}\" style=\"swimlane;fontStyle=1;childLayout=stackLayout;horizontal=1;startSize=26;fillColor={};strokeColor={};\" vertex=\"1\" parent=\"1\"><mxGeometry x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" as=\"geometry\"/></mxCell>\n",
            xml(&d.name),
            css(P.header),
            css(P.accent),
            t.position.x.round(),
            t.position.y.round(),
            size.x.round(),
            size.y.round()
        ));
        for (j, c) in d.columns.iter().enumerate() {
            cells.push_str(&format!(
                "<mxCell id=\"t{i}c{j}\" value=\"{}{} : {}\" style=\"text;align=left;spacingLeft=6;{}\" vertex=\"1\" parent=\"t{i}\"><mxGeometry y=\"{}\" width=\"{}\" height=\"19\" as=\"geometry\"/></mxCell>\n",
                if c.is_primary_key { "PK " } else { "" },
                xml(&c.name),
                xml(&c.type_name),
                if c.is_primary_key { "fontStyle=1;" } else { "" },
                26 + j * 19,
                size.x.round()
            ));
        }
    }
    for (k, r) in relations.iter().enumerate() {
        cells.push_str(&format!(
            "<mxCell id=\"r{k}\" value=\"{}\" style=\"edgeStyle=entityRelationEdgeStyle;endArrow=ERmandOne;startArrow=ERmany;\" edge=\"1\" parent=\"1\" source=\"t{}\" target=\"t{}\"><mxGeometry relative=\"1\" as=\"geometry\"/></mxCell>\n",
            xml(&r.name),
            r.from,
            r.to
        ));
    }
    format!(
        "<mxfile host=\"GoGoSql\"><diagram name=\"ER\"><mxGraphModel><root><mxCell id=\"0\"/><mxCell id=\"1\" parent=\"0\"/>\n{cells}</root></mxGraphModel></diagram></mxfile>\n"
    )
}

/// A note on the diagram.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErNote {
    pub x: f32,
    pub y: f32,
    pub text: String,
}

/// One table's place and colour in a saved layout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErPlacement {
    pub key: String,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub color: Option<[u8; 3]>,
}

/// The layout file (`.ggser`): enough to put a diagram of the same tables back as it was.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ErLayout {
    #[serde(default)]
    pub tables: Vec<ErPlacement>,
    #[serde(default)]
    pub notes: Vec<ErNote>,
    #[serde(default)]
    pub notation: String,
    #[serde(default)]
    pub keys_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plantuml_names_never_end_the_string_or_the_block() {
        let name = "odd\"name}\n{x";
        let text = puml(name);
        assert!(!text.contains(['"', '{', '}', '\n']), "{text}");
        assert_eq!(text, "odd<U+0022>name<U+007D> <U+007B>x");
    }
}
