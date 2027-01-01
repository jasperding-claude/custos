use super::Result;
use crate::client::Fault;
use crate::grants::identifier;
use std::collections::{BTreeMap, BTreeSet};

const HEADS: [&str; 10] = [
    "USE `",
    "CREATE DATABASE ",
    "DROP DATABASE ",
    "ALTER DATABASE ",
    "CREATE DEFINER=",
    "/*!50003 CREATE*/ ",
    "/*!50106 CREATE*/ ",
    "/*!50013 DEFINER=",
    "DELIMITER ",
    "-- Current Database: ",
];
const LINE: usize = 1024 * 1024;

pub struct Rules {
    pub databases: BTreeMap<String, String>,
    pub single: bool,
    pub own: bool,
    pub pause_events: bool,
    pub skip: &'static str,
}

#[derive(PartialEq)]
enum Mode {
    Start,
    Line,
    Pass,
}

pub struct Filter {
    rules: Rules,
    mode: Mode,
    line: Vec<u8>,
    body: bool,
    first: bool,
    skipping: bool,
}

pub fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn odd(what: &str) -> Fault {
    Fault::new(
        "unexpected_content",
        format!("备份内容与预期不符（{what}），为避免写入其他数据库，已停止"),
    )
}

fn without_definer(line: &str) -> Option<String> {
    let start = line.find("DEFINER=")?;
    let (_, rest) = identifier(&line[start + 8..])?;
    let (_, rest) = identifier(rest.strip_prefix('@')?)?;
    Some(format!("{}{rest}", &line[..start]))
}

fn unquoted(line: &str, wanted: &str) -> Option<usize> {
    let mut quote = None;
    let mut escape = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some(_) if escape => escape = false,
            Some(q) if c == '\\' && q != '`' => escape = true,
            Some(q) if c == q => quote = None,
            Some(_) => (),
            None if line[i..].starts_with(wanted) => return Some(i),
            None if matches!(c, '\'' | '"' | '`') => quote = Some(c),
            None => (),
        }
    }
    None
}

fn paused(line: &str) -> Option<String> {
    let start = unquoted(line, " ON COMPLETION ")? + " ON COMPLETION ".len();
    let rest = &line[start..];
    let rest = rest.strip_prefix("NOT ").unwrap_or(rest);
    let rest = rest.strip_prefix("PRESERVE ")?;
    let at = line.len() - rest.len();
    Some(match rest.strip_prefix("ENABLE") {
        Some(tail) => format!("{}DISABLE{tail}", &line[..at]),
        None => line.to_owned(),
    })
}

impl Filter {
    pub fn new(rules: Rules) -> Self {
        Self {
            rules,
            mode: Mode::Start,
            line: vec![],
            body: false,
            first: false,
            skipping: false,
        }
    }

    pub fn feed(&mut self, mut bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
        while let Some(first) = bytes.first() {
            match self.mode {
                Mode::Start | Mode::Line => {
                    self.line.push(*first);
                    bytes = &bytes[1..];
                    if *first == b'\n' {
                        self.finish(out)?;
                    } else if self.mode == Mode::Start {
                        let line = &self.line;
                        if HEADS.iter().any(|h| h.as_bytes() == line) {
                            self.mode = Mode::Line;
                        } else if !HEADS.iter().any(|h| h.as_bytes().starts_with(line)) {
                            self.emit(out);
                            self.mode = Mode::Pass;
                        }
                    } else if self.line.len() > LINE {
                        return Err(odd("单行过长"));
                    }
                }
                Mode::Pass => {
                    let end = bytes.iter().position(|b| *b == b'\n').map(|i| i + 1);
                    let (now, rest) = bytes.split_at(end.unwrap_or(bytes.len()));
                    if !self.skipping {
                        out.extend_from_slice(now);
                    }
                    if end.is_some() {
                        self.mode = Mode::Start;
                        self.first = false;
                    }
                    bytes = rest;
                }
            }
        }
        Ok(())
    }

    pub fn end(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.line.is_empty() {
            return Ok(());
        }
        self.finish(out)
    }

    fn emit(&mut self, out: &mut Vec<u8>) {
        if !self.skipping {
            out.extend_from_slice(&self.line);
        }
        self.line.clear();
    }

    fn finish(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.mode == Mode::Line {
            let line =
                String::from_utf8(std::mem::take(&mut self.line)).map_err(|_| odd("编码错误"))?;
            self.line = self.rewrite(&line)?.unwrap_or(line).into_bytes();
        }
        let delimiter = self.line.starts_with(b"DELIMITER ");
        self.emit(out);
        self.mode = Mode::Start;
        self.first = delimiter && self.body;
        Ok(())
    }

    fn target(&self, name: &str) -> Result<String> {
        let found = self.rules.databases.get(name);
        found
            .map(|n| quoted(n))
            .ok_or_else(|| odd(&format!("涉及数据库 {name}")))
    }

    fn rewrite(&mut self, line: &str) -> Result<Option<String>> {
        if let Some(mark) = line.strip_prefix("DELIMITER ") {
            self.body = mark.trim_end() != ";";
            return Ok(None);
        }
        if let Some(name) = line.strip_prefix("-- Current Database: ") {
            if !self.body {
                let name = identifier(name).ok_or_else(|| odd("库名无法识别"))?.0;
                self.skipping = name == self.rules.skip;
            }
            return Ok(None);
        }
        if self.skipping {
            return Ok(None);
        }
        if let Some(rest) = line.strip_prefix("ALTER DATABASE ") {
            let (name, rest) = identifier(rest).ok_or_else(|| odd("库名无法识别"))?;
            return Ok(Some(format!(
                "ALTER DATABASE {}{rest}",
                self.target(&name)?
            )));
        }
        let switch = ["USE ", "CREATE DATABASE ", "DROP DATABASE "]
            .iter()
            .any(|h| line.starts_with(h));
        if switch && !self.body {
            if self.rules.single {
                return Err(odd("单库备份中含有切换数据库的语句"));
            }
            let start = line.find('`').ok_or_else(|| odd("库名无法识别"))?;
            let (name, rest) = identifier(&line[start..]).ok_or_else(|| odd("库名无法识别"))?;
            return Ok(Some(format!(
                "{}{}{rest}",
                &line[..start],
                self.target(&name)?
            )));
        }
        let event = line.starts_with("/*!50106 CREATE*/ ");
        let view = line.starts_with("/*!50013 DEFINER=") && !self.body;
        if !(event && self.body || view || self.first) {
            return Ok(None);
        }
        let mut line = line.to_owned();
        if self.rules.own {
            line = without_definer(&line).unwrap_or(line);
        }
        if event && self.rules.pause_events {
            line = paused(&line).ok_or_else(|| odd("事件定义无法识别"))?;
        }
        Ok(Some(line))
    }
}

#[derive(Default)]
pub struct Contents {
    pub databases: BTreeSet<String>,
    pub drops: BTreeSet<String>,
    pub head: Vec<String>,
    pub size: u64,
    pub complete: bool,
    pub unqualified: bool,
    line: Vec<u8>,
    used: bool,
}

const HEAD: usize = 12;

fn word(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if s.starts_with('`') {
        return identifier(s);
    }
    let end = s
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '-')))
        .unwrap_or(s.len());
    (end > 0).then(|| (s[..end].to_owned(), &s[end..]))
}

fn after<'a>(s: &'a str, words: &[&str]) -> Option<&'a str> {
    words.iter().try_fold(s, |s, w| {
        let s = s.trim_start();
        let head = s.get(..w.len())?;
        let tail = &s[w.len()..];
        (head.eq_ignore_ascii_case(w) && !tail.starts_with(|c: char| c.is_alphanumeric()))
            .then_some(tail)
    })
}

fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        let body = &rest[i + 2..];
        let (inner, tail) = body.split_once("*/").unwrap_or((body, ""));
        if let Some(inner) = inner.strip_prefix('!') {
            out.push(' ');
            out.push_str(inner.trim_start_matches(|c: char| c.is_ascii_digit()));
            out.push(' ');
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

impl Contents {
    pub fn feed(&mut self, bytes: &[u8]) {
        self.size += bytes.len() as u64;
        let mut rest = bytes;
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == b'\n');
            let (now, next) = rest.split_at(end.map_or(rest.len(), |i| i + 1));
            let room = 4096usize.saturating_sub(self.line.len());
            self.line.extend_from_slice(&now[..now.len().min(room)]);
            if end.is_some() {
                self.end_line();
            }
            rest = next;
        }
    }

    pub fn end_line(&mut self) {
        let line = String::from_utf8_lossy(&self.line).into_owned();
        self.line.clear();
        let line = line.trim();
        if self.head.len() < HEAD && !line.is_empty() {
            let shown: String = line.chars().filter(|c| !c.is_control()).take(160).collect();
            self.head.push(shown);
        }
        if line.is_empty() || line.starts_with("--") || line.starts_with('#') {
            return;
        }
        for statement in plain(line).split(';').take(20) {
            self.statement(statement);
        }
    }

    fn statement(&mut self, s: &str) {
        const EXISTS: [&[&str]; 3] = [&["IF", "NOT", "EXISTS"], &["IF", "EXISTS"], &["IGNORE"]];
        let optional = |s| EXISTS.iter().find_map(|w| after(s, w)).unwrap_or(s);
        if let Some((name, _)) = after(s, &["USE"]).and_then(word) {
            self.databases.insert(name);
            self.used = true;
            return;
        }
        for kind in ["DATABASE", "SCHEMA"] {
            for verb in ["CREATE", "ALTER", "DROP"] {
                if let Some((name, _)) = after(s, &[verb, kind]).and_then(|s| word(optional(s))) {
                    if verb == "DROP" {
                        self.drops.insert(name.clone());
                    }
                    self.databases.insert(name);
                    return;
                }
            }
        }
        const WRITES: [&[&str]; 13] = [
            &["INSERT", "INTO"],
            &["INSERT", "IGNORE", "INTO"],
            &["REPLACE", "INTO"],
            &["CREATE", "TABLE"],
            &["DROP", "TABLE"],
            &["ALTER", "TABLE"],
            &["TRUNCATE", "TABLE"],
            &["TRUNCATE"],
            &["DROP", "VIEW"],
            &["CREATE", "VIEW"],
            &["DELETE", "FROM"],
            &["UPDATE"],
            &["LOCK", "TABLES"],
        ];
        for words in WRITES {
            let Some((name, rest)) = after(s, words).and_then(|s| word(optional(s))) else {
                continue;
            };
            if rest.trim_start().starts_with('.') {
                self.databases.insert(name);
            } else if !self.used {
                self.unqualified = true;
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(single: bool) -> Rules {
        Rules {
            databases: [("a`b".into(), "new".into()), ("c".into(), "c2".into())].into(),
            single,
            own: true,
            pause_events: true,
            skip: "mysql",
        }
    }

    fn apply(rules: impl Fn() -> Rules, text: &str) -> Result<String> {
        let mut outputs = vec![];
        for size in [1, 3, 4096] {
            let mut f = Filter::new(rules());
            let mut out = vec![];
            for part in text.as_bytes().chunks(size) {
                f.feed(part, &mut out)?;
            }
            f.end(&mut out)?;
            outputs.push(String::from_utf8_lossy(&out).into_owned());
        }
        assert!(outputs.iter().all(|o| *o == outputs[0]));
        Ok(outputs.remove(0))
    }

    #[test]
    fn rewrite() -> Result<()> {
        let text = r"-- Current Database: `a``b`
CREATE DATABASE /*!32312 IF NOT EXISTS*/ `a``b` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;
USE `a``b`;
INSERT INTO `t` VALUES ('USE `x`;');
ALTER DATABASE `a``b` CHARACTER SET latin1 COLLATE latin1_swedish_ci ;
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`ro``ot`@`%`*/ /*!50003 TRIGGER `tr` BEGIN
USE `kept`
CREATE DEFINER=`kept`@`%`
END */;;
DELIMITER ;
DELIMITER ;;
ALTER DATABASE `a``b` CHARACTER SET latin1 ;;
/*!50106 CREATE*/ /*!50117 DEFINER=`root`@`%`*/ /*!50106 EVENT `x ON COMPLETION PRESERVE ENABLE` ON SCHEDULE EVERY 1 DAY STARTS '2026' ON COMPLETION NOT PRESERVE ENABLE COMMENT 'ENABLE' DO select 1 */ ;;
DELIMITER ;
/*!50013 DEFINER=`root`@`%` SQL SECURITY DEFINER */
-- Current Database: `mysql`
CREATE DATABASE `mysql`;
INSERT INTO `user` VALUES (1);
-- Current Database: `c`
USE `c`;
last";
        let expected = r"-- Current Database: `a``b`
CREATE DATABASE /*!32312 IF NOT EXISTS*/ `new` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;
USE `new`;
INSERT INTO `t` VALUES ('USE `x`;');
ALTER DATABASE `new` CHARACTER SET latin1 COLLATE latin1_swedish_ci ;
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 */ /*!50003 TRIGGER `tr` BEGIN
USE `kept`
CREATE DEFINER=`kept`@`%`
END */;;
DELIMITER ;
DELIMITER ;;
ALTER DATABASE `new` CHARACTER SET latin1 ;;
/*!50106 CREATE*/ /*!50117 */ /*!50106 EVENT `x ON COMPLETION PRESERVE ENABLE` ON SCHEDULE EVERY 1 DAY STARTS '2026' ON COMPLETION NOT PRESERVE DISABLE COMMENT 'ENABLE' DO select 1 */ ;;
DELIMITER ;
/*!50013  SQL SECURITY DEFINER */
-- Current Database: `c`
USE `c2`;
last";
        assert_eq!(apply(|| rules(false), text)?, expected);
        Ok(())
    }

    #[test]
    fn limits_and_bodies() {
        assert_eq!(unquoted("ß' fake'", "fake"), None);
        let event = "x ON COMPLETION PRESERVE DISABLE";
        assert_eq!(paused(event).as_deref(), Some(event));
        let text = "DELIMITER ;;\n-- Current Database: `mysql`\nSELECT 1;;\n";
        assert_eq!(apply(|| rules(false), text).unwrap(), text);
        let mut f = Filter::new(rules(false));
        let mut out = vec![];
        f.feed(b"USE `", &mut out).unwrap();
        assert!(
            f.feed(&vec![b'a'; LINE], &mut out)
                .unwrap_err()
                .message
                .contains("单行过长")
        );
        assert!(out.is_empty());
        let mut c = Contents::default();
        c.feed(b"/* DROP DATABASE a */ CREATE DATABASE b;\n");
        assert!(c.drops.is_empty() && c.databases.contains("b"));
    }
    #[test]
    fn refuse() {
        for (single, text) in [
            (true, "USE `a``b`;\n"),
            (true, "CREATE DATABASE `c`;\n"),
            (false, "USE `other`;\n"),
            (false, "DROP DATABASE IF EXISTS `other`;"),
            (true, "ALTER DATABASE `other` CHARACTER SET latin1;\n"),
        ] {
            assert!(apply(|| rules(single), text).is_err(), "{text}");
        }
    }

    #[test]
    fn contents() {
        let mut c = Contents::default();
        for part in "# note\nuse Shop;\ninsert into `x y`.`t` values (1);\n\
            CREATE TABLE IF NOT EXISTS plain (id int);\n/*!40000 DROP DATABASE IF EXISTS `gone`*/;\n\
            select 1; update other.t set n=1;\nuser_table\n-- use skipped;\n"
            .as_bytes()
            .chunks(5)
        {
            c.feed(part);
        }
        let names: Vec<_> = c.databases.iter().map(String::as_str).collect();
        assert_eq!(names, ["Shop", "gone", "other", "x y"]);
        assert_eq!(c.drops.len(), 1);
        assert!(!c.unqualified && c.head[0] == "# note");
        let mut c = Contents::default();
        c.feed(b"insert into t values (1)");
        c.end_line();
        assert!(c.unqualified && c.databases.is_empty());
    }
}
