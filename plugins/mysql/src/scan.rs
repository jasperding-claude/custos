#[derive(Debug, PartialEq)]
pub enum Event {
    Database(String),
    Table(String),
    Data(u64),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Start,
    Comment,
    Skip,
    Header,
    Values,
    Text,
    Escape,
}

pub struct Scanner {
    mode: Mode,
    line: Vec<u8>,
    quoted: bool,
    depth: u32,
    data: bool,
    body: bool,
    rows: u64,
    pub completed: bool,
}

const LINE: usize = 1024;

fn name(line: &str) -> Option<String> {
    let start = line.find('`')?;
    let end = line.rfind('`').filter(|e| *e > start)?;
    Some(line[start + 1..end].replace("``", "`"))
}

impl Scanner {
    pub fn new() -> Self {
        Self {
            mode: Mode::Start,
            line: Vec::with_capacity(LINE),
            quoted: false,
            depth: 0,
            data: false,
            body: false,
            rows: 0,
            completed: false,
        }
    }

    pub fn feed(&mut self, mut bytes: &[u8], events: &mut Vec<Event>) {
        fn after(bytes: &[u8], stop: impl Fn(u8) -> bool) -> Option<(u8, &[u8])> {
            let i = bytes.iter().position(|b| stop(*b))?;
            Some((bytes[i], &bytes[i + 1..]))
        }
        while let [first, rest @ ..] = bytes {
            let next = match self.mode {
                Mode::Start => {
                    if *first == b'\n' {
                        self.end(events);
                    } else {
                        self.line.push(*first);
                        self.classify(events);
                    }
                    Some(rest)
                }
                Mode::Comment => {
                    if *first == b'\n' {
                        self.end(events);
                    } else if self.line.len() < LINE {
                        self.line.push(*first);
                    }
                    Some(rest)
                }
                Mode::Skip => after(bytes, |b| b == b'\n').map(|(_, rest)| {
                    self.end(events);
                    rest
                }),
                Mode::Header => {
                    match first {
                        b'`' => self.quoted = !self.quoted,
                        b'V' if !self.quoted => {
                            self.mode = Mode::Values;
                            self.depth = 0;
                        }
                        b'\n' => self.end(events),
                        _ => (),
                    }
                    Some(rest)
                }
                Mode::Values => after(bytes, |b| matches!(b, b'\'' | b'(' | b')' | b'\n')).map(
                    |(found, rest)| {
                        match found {
                            b'\'' => self.mode = Mode::Text,
                            b'(' => {
                                self.rows += u64::from(self.depth == 0);
                                self.depth += 1;
                            }
                            b')' => self.depth = self.depth.saturating_sub(1),
                            _ => self.end(events),
                        }
                        rest
                    },
                ),
                Mode::Text => after(bytes, |b| b == b'\'' || b == b'\\').map(|(found, rest)| {
                    self.mode = if found == b'\'' {
                        Mode::Values
                    } else {
                        Mode::Escape
                    };
                    rest
                }),
                Mode::Escape => {
                    self.mode = Mode::Text;
                    Some(rest)
                }
            };
            let Some(next) = next else { return };
            bytes = next;
        }
    }

    fn classify(&mut self, events: &mut Vec<Event>) {
        const INSERT: &[u8] = b"INSERT INTO ";
        self.completed = false;
        let line = &self.line;
        if line == b"-- " || line == b"DELIMITER " {
            self.mode = Mode::Comment;
        } else if line == INSERT && self.data && !self.body {
            self.mode = Mode::Header;
            self.quoted = false;
        } else if line == b"UNLOCK TABLES" {
            self.close(events);
            self.mode = Mode::Skip;
        } else if ![&b"-- "[..], b"DELIMITER ", b"UNLOCK TABLES", INSERT]
            .iter()
            .any(|p| p.starts_with(line))
        {
            self.mode = Mode::Skip;
        }
    }

    fn close(&mut self, events: &mut Vec<Event>) {
        if std::mem::take(&mut self.data) {
            events.push(Event::Data(std::mem::take(&mut self.rows)));
        }
    }

    fn end(&mut self, events: &mut Vec<Event>) {
        if self.mode == Mode::Comment {
            let line = String::from_utf8_lossy(&self.line).into_owned();
            if let Some(mark) = line.strip_prefix("DELIMITER ") {
                self.body = mark.trim_end() != ";";
            } else if self.body {
            } else if line.starts_with("-- Current Database: ") {
                self.close(events);
                events.extend(name(&line).map(Event::Database));
            } else if line.starts_with("-- Table structure for table ") {
                self.close(events);
                events.extend(name(&line).map(Event::Table));
            } else if line.starts_with("-- Dumping data for table ") {
                self.close(events);
                events.extend(name(&line).map(Event::Table));
                self.data = true;
            } else if line.starts_with("-- Dump completed") {
                self.close(events);
                self.completed = true;
            }
        }
        self.line.clear();
        self.mode = Mode::Start;
    }
}

#[test]
fn scan() {
    let dump = r"-- MySQL dump
-- Current Database: `shop`
CREATE DATABASE `shop`;
-- Table structure for table `a``b`
CREATE TABLE `a``b` (
  `V(` int COMMENT 'x (1),(2)'
);
-- Dumping data for table `a``b`
LOCK TABLES `a``b` WRITE;
INSERT INTO `a``b` (`V(`, `c`) VALUES (1,'(\'),(\\'),(2,_binary 'x\n(');
INSERT INTO `a``b` VALUES (3,0x28),(-4,NULL),(5,'''');
UNLOCK TABLES;
DELIMITER ;;
CREATE TRIGGER x BEGIN
-- Dumping data for table `fake`
INSERT INTO `a``b` VALUES (1);
-- Dump completed
END ;;
DELIMITER ;
-- Table structure for table `empty`
-- Dumping data for table `empty`
UNLOCK TABLES;
-- Dump completed on 2026-12-30
";
    let table = |s: &str| Event::Table(s.into());
    let expected = [
        Event::Database("shop".into()),
        table("a`b"),
        table("a`b"),
        Event::Data(5),
        table("empty"),
        table("empty"),
        Event::Data(0),
    ];
    for size in [1, 2, 7, 4096] {
        let mut s = Scanner::new();
        let mut events = vec![];
        for part in dump.as_bytes().chunks(size) {
            s.feed(part, &mut events);
        }
        assert_eq!(events, expected, "chunk size {size}");
        assert!(s.completed);
        s.feed(b"\n", &mut events);
        assert!(s.completed);
        s.feed(b"x", &mut events);
        assert!(!s.completed);
    }
}

#[test]
fn clipped_comment_and_partial_header() {
    let mut s = Scanner::new();
    let mut events = vec![];
    s.feed(format!("-- {}\n-- Dumping data for table `t`\nINSERT INTO `t`\nINSERT INTO `t` VALUES (1);\nUNLOCK TABLES;\n","x".repeat(LINE)).as_bytes(),&mut events);
    assert_eq!(events, [Event::Table("t".into()), Event::Data(1)]);
    assert!(!s.completed);
}
