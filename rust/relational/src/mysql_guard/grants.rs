//! Account admission rules for SHOW GRANTS lines from MySQL and MariaDB.

use super::{Kind, Token, grant_tokens};

#[derive(Debug, PartialEq, Eq)]
pub enum GrantError {
    Unverifiable,
    Capability(String),
}

type Result<T> = std::result::Result<T, GrantError>;

fn capability(reason: &str) -> GrantError {
    GrantError::Capability(reason.into())
}

fn check_privilege(name: &str) -> Result<()> {
    match name {
        "" => Err(GrantError::Unverifiable),
        "USAGE"
        | "SELECT"
        | "SHOW VIEW"
        | "SHOW DATABASES"
        | "EXECUTE"
        | "PROCESS"
        | "LOCK TABLES"
        | "REPLICATION CLIENT"
        | "BINLOG MONITOR"
        | "SLAVE MONITOR"
        | "REPLICA MONITOR"
        | "SHOW_ROUTINE"
        | "SHOW CREATE ROUTINE" => Ok(()),
        _ => Err(GrantError::Capability(format!("{name} privileges"))),
    }
}

fn privileges(tokens: &[Token<'_>]) -> Result<()> {
    let mut name = String::new();
    let mut depth = 0usize;
    for t in tokens {
        if t.symbol(b"(") {
            depth += 1;
        } else if t.symbol(b")") {
            depth = depth.checked_sub(1).ok_or(GrantError::Unverifiable)?;
        } else if depth > 0 {
            continue;
        }
        // Column lists describe scope.
        else if t.symbol(b",") {
            check_privilege(&name)?;
            name.clear();
        } else if t.kind == Kind::Word {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(
                &std::str::from_utf8(t.raw)
                    .map_err(|_| GrantError::Unverifiable)?
                    .to_uppercase(),
            );
        } else {
            return Err(GrantError::Unverifiable);
        }
    }
    check_privilege(&name)
}

/// Check one bounded server grant. The driver collects all applicable roles separately.
pub fn audit_grant(line: &[u8]) -> Result<()> {
    let tokens = grant_tokens(line).map_err(|_| GrantError::Unverifiable)?;
    let (first, tokens) = tokens.split_first().ok_or(GrantError::Unverifiable)?;
    if first.word(b"REVOKE")
        || (first.word(b"SET")
            && tokens.first().is_some_and(|t| t.word(b"DEFAULT"))
            && tokens.get(1).is_some_and(|t| t.word(b"ROLE")))
    {
        return Ok(());
    }
    if !first.word(b"GRANT") {
        return Err(GrantError::Unverifiable);
    }
    let (mut on, mut to, mut depth) = (None, None, 0usize);
    for (i, t) in tokens.iter().enumerate() {
        if t.symbol(b"(") {
            depth += 1;
        } else if t.symbol(b")") {
            depth = depth.checked_sub(1).ok_or(GrantError::Unverifiable)?;
        } else if depth == 0 && to.is_none() {
            if t.word(b"ON") {
                on.get_or_insert(i);
            }
            if t.word(b"TO") {
                to = Some(i);
            }
        }
    }
    let to = to
        .filter(|&i| i > 0 && depth == 0)
        .ok_or(GrantError::Unverifiable)?;
    let tail = &tokens[to + 1..];
    for pair in tail.windows(2) {
        if pair[1].word(b"OPTION") {
            if pair[0].word(b"GRANT") {
                return Err(capability("privilege administration grants"));
            }
            if pair[0].word(b"ADMIN") {
                return Err(capability("role administration grants"));
            }
        }
    }
    match on {
        None if !tail.is_empty() && !tokens[..to].iter().any(|t| t.kind == Kind::Word) => Ok(()),
        None | Some(0) => Err(GrantError::Unverifiable),
        Some(1) if tokens[0].word(b"PROXY") => Err(capability("proxy privileges")),
        Some(end) => privileges(&tokens[..end]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_grant_decisions() {
        for line in [
            "GRANT USAGE ON *.* TO `reader`@`%`",
            "GRANT SELECT, SHOW VIEW ON `app`.* TO `reader`@`%`",
            "GRANT SELECT (`id`, `name`) ON `app`.`items` TO `reader`@`%`",
            "GRANT EXECUTE ON PROCEDURE `app`.`p` TO `reader`@`%`",
            "GRANT PROCESS, REPLICATION CLIENT, SHOW DATABASES, LOCK TABLES ON *.* TO `reader`@`%`",
            "GRANT SHOW_ROUTINE ON *.* TO `reader`@`%`",
            "GRANT `analyst`@`%`,`viewer`@`%` TO `reader`@`%`",
            "REVOKE INSERT ON `mysql`.* FROM `reader`@`%`",
            "GRANT BINLOG MONITOR, SLAVE MONITOR ON *.* TO `reader`@`%` IDENTIFIED BY PASSWORD '*0123456789ABCDEF0123456789ABCDEF01234567'",
            "GRANT USAGE ON *.* TO `reader`@`%` IDENTIFIED VIA ed25519 USING PASSWORD('secret-sentinel') REQUIRE SSL WITH MAX_QUERIES_PER_HOUR 10",
            "GRANT `viewer` TO `reader`@`%`",
            "SET DEFAULT ROLE `viewer` FOR `reader`@`%`",
            "GRANT SHOW CREATE ROUTINE ON `app`.* TO `viewer`",
        ] {
            assert_eq!(audit_grant(line.as_bytes()), Ok(()));
        }
        for (line, reason) in [
            ("GRANT SELECT, INSERT ON `app`.* TO `reader`@`%`", "INSERT"),
            (
                "GRANT SELECT (`id`), UPDATE (`name`) ON `app`.`items` TO `reader`@`%`",
                "UPDATE",
            ),
            (
                "GRANT REFERENCES (`id`) ON `app`.`items` TO `reader`@`%`",
                "REFERENCES",
            ),
            (
                "GRANT ALL PRIVILEGES ON `app`.* TO `reader`@`%`",
                "ALL PRIVILEGES",
            ),
            ("GRANT ALL ON *.* TO `reader`@`%`", "ALL"),
            (
                "GRANT CREATE TEMPORARY TABLES ON `app`.* TO `reader`@`%`",
                "CREATE TEMPORARY TABLES",
            ),
            ("GRANT TRIGGER ON `app`.* TO `reader`@`%`", "TRIGGER"),
            ("GRANT EVENT ON `app`.* TO `reader`@`%`", "EVENT"),
            ("GRANT FILE ON *.* TO `reader`@`%`", "FILE"),
            ("GRANT SUPER ON *.* TO `reader`@`%`", "SUPER"),
            (
                "GRANT BACKUP_ADMIN,SHOW_ROUTINE ON *.* TO `reader`@`%`",
                "BACKUP_ADMIN",
            ),
            (
                "GRANT REPLICATION SLAVE ON *.* TO `reader`@`%`",
                "REPLICATION SLAVE",
            ),
            (
                "GRANT SELECT ON `app`.* TO `reader`@`%` WITH GRANT OPTION",
                "privilege administration",
            ),
            (
                "GRANT USAGE ON *.* TO `reader`@`%` WITH MAX_USER_CONNECTIONS 2 GRANT OPTION",
                "privilege administration",
            ),
            (
                "GRANT `writer`@`%` TO `reader`@`%` WITH ADMIN OPTION",
                "role administration",
            ),
            ("GRANT PROXY ON `admin`@`%` TO `reader`@`%`", "proxy"),
            (
                "GRANT DELETE HISTORY ON `app`.* TO `reader`",
                "DELETE HISTORY",
            ),
        ] {
            assert!(
                matches!(audit_grant(line.as_bytes()),Err(GrantError::Capability(c)) if c.contains(reason))
            );
        }
        for line in [
            "",
            "CREATE USER `x`",
            "GRANT SELECT TO",
            "GRANT ON *.* TO `r`",
            "GRANT SELECT /*!50000 , INSERT */ ON *.* TO `r`",
            "GRANT 'quoted' ON *.* TO `r`",
        ] {
            assert!(audit_grant(line.as_bytes()).is_err());
        }
    }
}
