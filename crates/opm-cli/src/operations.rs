use opm_config::OpmConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    Install,
    Remove,
    Search,
    Refresh,
    Upgrade,
    Fetch,
    Verify,
    Build,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedOperation {
    pub operation: Operation,
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationPlan {
    pub steps: Vec<PlannedOperation>,
}

fn resolve_operation(name: &str, config: &OpmConfig) -> Option<Operation> {
    let normalized = name.to_lowercase();

    let direct = match normalized.as_str() {
        "install" | "deploy" => Some(Operation::Install),
        "remove" | "purge" => Some(Operation::Remove),
        "search" | "scout" => Some(Operation::Search),
        "update" | "sync" | "refresh" => Some(Operation::Refresh),
        "upgrade" => Some(Operation::Upgrade),
        "fetch" => Some(Operation::Fetch),
        "verify" => Some(Operation::Verify),
        "build" => Some(Operation::Build),
        _ => None,
    };

    if direct.is_some() {
        return direct;
    }

    for (canonical, alias) in &config.commands {
        if alias.eq_ignore_ascii_case(name) {
            return resolve_operation(canonical, config);
        }
    }

    None
}

fn step(operation: Operation, target: Option<&str>) -> PlannedOperation {
    PlannedOperation {
        operation,
        target: target.map(str::to_string),
    }
}

pub fn parse_command(
    args: &[String],
    personality: &str,
    config: &OpmConfig,
) -> Result<OperationPlan, String> {
    if args.is_empty() {
        return Err("No operation was provided".into());
    }

    let command = &args[0];

    // Pacman-style commands.
    if personality == "pacman" && command.starts_with('-') {
        let flag = command.as_str();

        let steps = match flag {
            "-Syu" => vec![
                step(Operation::Refresh, None),
                step(Operation::Upgrade, None),
            ],
            "-Sy" => vec![step(Operation::Refresh, None)],
            "-Su" => vec![step(Operation::Upgrade, None)],
            "-S" => vec![step(Operation::Install, Some(required_target(args)?))],
            "-R" => vec![step(Operation::Remove, Some(required_target(args)?))],
            "-Ss" => vec![step(Operation::Search, Some(required_target(args)?))],
            _ => return Err(format!("Unsupported Pacman-style flag: {flag}")),
        };

        return Ok(OperationPlan { steps });
    }

    // Configurable compact shortcuts, such as -sfd.
    if command.starts_with('-') && command.len() > 2 {
        let letters: Vec<char> = command[1..].chars().collect();

        if letters
            .iter()
            .all(|letter| config.shortcuts.contains_key(&letter.to_string()))
        {
            let mut steps = Vec::new();

            for letter in letters {
                let key = letter.to_string();
                let name = &config.shortcuts[&key];

                let operation = resolve_operation(name, config)
                    .ok_or_else(|| format!("Unknown shortcut operation: {name}"))?;

                steps.push(step(operation, None));
            }

            return Ok(OperationPlan { steps });
        }
    }

    let operation = resolve_operation(command, config)
        .ok_or_else(|| format!("Unknown operation: {command}"))?;

    let target = match operation {
        Operation::Install | Operation::Remove | Operation::Search => Some(required_target(args)?),
        _ => None,
    };

    Ok(OperationPlan {
        steps: vec![step(operation, target)],
    })
}

fn required_target(args: &[String]) -> Result<&str, String> {
    args.get(1)
        .map(String::as_str)
        .filter(|target| !target.trim().is_empty())
        .ok_or_else(|| "This operation requires a package name or search term".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn config() -> OpmConfig {
        OpmConfig {
            commands: BTreeMap::from([
                ("install".into(), "deploy".into()),
                ("remove".into(), "purge".into()),
                ("search".into(), "scout".into()),
            ]),
            shortcuts: BTreeMap::from([
                ("s".into(), "sync".into()),
                ("f".into(), "fetch".into()),
                ("d".into(), "deploy".into()),
                ("u".into(), "upgrade".into()),
                ("v".into(), "verify".into()),
                ("b".into(), "build".into()),
            ]),
            ..OpmConfig::default()
        }
    }

    fn parse(args: &[&str], personality: &str) -> OperationPlan {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse_command(&args, personality, &config()).unwrap()
    }

    #[test]
    fn parses_standard_install() {
        assert_eq!(
            parse(&["install", "hello"], "custom").steps[0],
            step(Operation::Install, Some("hello"))
        );
    }

    #[test]
    fn parses_custom_install_alias() {
        assert_eq!(
            parse(&["deploy", "hello"], "custom").steps[0],
            step(Operation::Install, Some("hello"))
        );
    }

    #[test]
    fn parses_pacman_install() {
        assert_eq!(
            parse(&["-S", "hello"], "pacman").steps[0],
            step(Operation::Install, Some("hello"))
        );
    }

    #[test]
    fn parses_pacman_remove() {
        assert_eq!(
            parse(&["-R", "hello"], "pacman").steps[0],
            step(Operation::Remove, Some("hello"))
        );
    }

    #[test]
    fn parses_pacman_search() {
        assert_eq!(
            parse(&["-Ss", "python"], "pacman").steps[0],
            step(Operation::Search, Some("python"))
        );
    }

    #[test]
    fn parses_pacman_system_upgrade() {
        assert_eq!(
            parse(&["-Syu"], "pacman").steps,
            vec![
                step(Operation::Refresh, None),
                step(Operation::Upgrade, None),
            ]
        );
    }

    #[test]
    fn parses_custom_shortcut_sequence() {
        assert_eq!(
            parse(&["-sfd"], "custom").steps,
            vec![
                step(Operation::Refresh, None),
                step(Operation::Fetch, None),
                step(Operation::Install, None),
            ]
        );
    }

    #[test]
    fn rejects_missing_package() {
        let args = vec!["install".to_string()];

        assert!(parse_command(&args, "custom", &config()).is_err());
    }

    #[test]
    fn rejects_unknown_operation() {
        let args = vec!["teleport".to_string()];

        assert!(parse_command(&args, "custom", &config()).is_err());
    }
}
