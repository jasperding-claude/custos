//! 从 SHOW GRANTS 判断权限。权限不足时 mysqldump 会静默略过部分对象，因此须事先检查。
use super::Result;
use crate::client::{Db, QUERY, text};
use std::collections::HashSet;

#[derive(PartialEq, Debug)]
enum Scope {
    Global,
    /// 库名模式，`_` 与 `%` 为通配符。
    Database(String),
    Table(String, String),
}

struct Grant {
    scope: Scope,
    privileges: HashSet<String>,
    revoke: bool,
}

pub struct Grants(Vec<Grant>);

/// 读取一个标识符，返回内容与剩余部分。
pub fn identifier(s: &str) -> Option<(String, &str)> {
    let quote = s.chars().next()?;
    if quote == '*' {
        return Some(("*".into(), &s[1..]));
    }
    if quote != '`' && quote != '"' {
        return None;
    }
    let mut name = String::new();
    let mut chars = s.char_indices().skip(1).peekable();
    while let Some((i, c)) = chars.next() {
        if c != quote {
            name.push(c);
        } else if chars.peek().is_some_and(|(_, next)| *next == quote) {
            name.push(quote);
            chars.next();
        } else {
            return Some((name, &s[i + 1..]));
        }
    }
    None
}

fn parse(line: &str) -> Option<Grant> {
    let (revoke, rest) = match line.strip_prefix("GRANT ") {
        Some(rest) => (false, rest),
        None => (true, line.strip_prefix("REVOKE ")?),
    };
    // 授予角色的语句没有 ON。权限名不含引号，列权限的括号内可能有。
    let (names, rest) = rest.split_once(" ON ")?;
    let rest = rest.strip_prefix("TABLE ").unwrap_or(rest);
    let (database, rest) = identifier(rest)?;
    let (table, _) = identifier(rest.strip_prefix('.')?)?;
    let scope = match (database.as_str(), table.as_str()) {
        ("*", "*") => Scope::Global,
        (_, "*") => Scope::Database(database),
        _ => Scope::Table(database, table),
    };
    let mut depth = 0;
    let privileges = names
        .split(|c| {
            depth += i32::from(c == '(') - i32::from(c == ')');
            c == ',' && depth == 0
        })
        // 只授予部分列的权限不算数。
        .filter(|p| !p.contains('('))
        .map(|p| p.trim().to_uppercase())
        .collect();
    Some(Grant {
        scope,
        privileges,
        revoke,
    })
}

/// 库级授权的模式匹配，反斜杠转义通配符。
fn matches(pattern: &[char], name: &[char]) -> bool {
    match pattern {
        [] => name.is_empty(),
        ['%', rest @ ..] => (0..=name.len()).any(|i| matches(rest, &name[i..])),
        ['\\', c, rest @ ..] => name.first() == Some(c) && matches(rest, &name[1..]),
        ['_', rest @ ..] => !name.is_empty() && matches(rest, &name[1..]),
        [c, rest @ ..] => name.first() == Some(c) && matches(rest, &name[1..]),
    }
}

impl Grant {
    fn holds(&self, privilege: &str) -> bool {
        self.privileges.contains(privilege)
            || self.privileges.contains("ALL PRIVILEGES")
            || self.privileges.contains("ALL")
    }
}

impl Grants {
    pub async fn load(db: &mut Db) -> Result<Self> {
        let mut sql = "SHOW GRANTS".to_owned();
        if !db.maria && db.number >= (8, 0, 0) {
            // 账号自身的授权不含角色带来的部分。
            let roles = db.rows("SELECT CURRENT_ROLE()", (), QUERY).await?;
            if let Some(roles) = roles.first().and_then(|r| text(r, 0))
                && roles != "NONE"
                && !roles.is_empty()
            {
                sql = format!("SHOW GRANTS FOR CURRENT_USER() USING {roles}");
            }
        }
        let rows = db.rows(&sql, (), QUERY).await?;
        let lines = rows.iter().filter_map(|r| text(r, 0));
        Ok(Self(lines.filter_map(|l| parse(&l)).collect()))
    }

    pub fn global(&self, privilege: &str) -> bool {
        let find = |revoke| {
            self.0
                .iter()
                .any(|g| g.revoke == revoke && g.scope == Scope::Global && g.holds(privilege))
        };
        find(false) && !find(true)
    }

    pub fn database(&self, name: &str, privilege: &str) -> bool {
        let chars: Vec<_> = name.chars().collect();
        let find = |revoke| {
            self.0.iter().any(|g| {
                g.revoke == revoke
                    && g.holds(privilege)
                    && matches!(&g.scope, Scope::Database(p)
                        if matches(&p.chars().collect::<Vec<_>>(), &chars))
            })
        };
        // 部分撤销只针对全局授权。
        find(false) || (self.global(privilege) && !find(true))
    }

    pub fn table(&self, database: &str, table: &str, privilege: &str) -> bool {
        self.database(database, privilege)
            || self.0.iter().any(|g| {
                !g.revoke
                    && g.holds(privilege)
                    && matches!(&g.scope, Scope::Table(d, t) if d == database && t == table)
            })
    }

    /// 是否能看到库中的全部存储过程与函数。能看到但无权读取内容时，另行报错。
    pub fn routines(&self, database: &str) -> bool {
        self.global("SELECT")
            || self.global("SHOW_ROUTINE")
            || self.table("mysql", "proc", "SELECT")
            || ["EXECUTE", "ALTER ROUTINE", "CREATE ROUTINE"]
                .iter()
                .any(|p| self.database(database, p))
    }
}

#[test]
fn grants() {
    let load = |lines: &[&str]| Grants(lines.iter().filter_map(|l| parse(l)).collect());
    let g = load(&[
        "GRANT USAGE ON *.* TO `u`@`%`",
        "GRANT SELECT, SHOW VIEW, TRIGGER ON `shop\\_a`.* TO `u`@`%`",
        "GRANT ALL PRIVILEGES ON `we``ird%`.* TO `u`@`%`",
        "GRANT SELECT (`a, b`), INSERT ON `x`.`t` TO `u`@`%`",
        "GRANT EXECUTE ON PROCEDURE `x`.`p` TO `u`@`%`",
        "GRANT `role`@`%` TO `u`@`%`",
    ]);
    assert!(g.database("shop_a", "TRIGGER") && !g.database("shopxa", "TRIGGER"));
    assert!(!g.database("shop_a", "EVENT") && !g.global("SELECT"));
    assert!(g.database("we`ird1", "EVENT"));
    assert!(g.table("x", "t", "INSERT") && !g.table("x", "t", "SELECT"));
    assert!(!g.database("x", "INSERT") && !g.routines("x") && g.routines("we`ird"));
    let g = load(&[
        "GRANT SELECT, TRIGGER ON *.* TO \"u\"@\"%\" WITH GRANT OPTION",
        "GRANT SHOW_ROUTINE ON *.* TO `u`@`%`",
        "REVOKE SELECT ON `hr`.* FROM `u`@`%`",
    ]);
    assert!(g.global("SHOW_ROUTINE") && g.database("shop", "SELECT"));
    assert!(!g.database("hr", "SELECT") && g.database("hr", "TRIGGER"));
}
