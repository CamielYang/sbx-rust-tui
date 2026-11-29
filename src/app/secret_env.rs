//! Writing custom-secret placeholders into a sandbox's persistent environment.
//!
//! `sbx secret set-custom` stores the real value on the host and hands the
//! sandbox a placeholder instead. The placeholder only reaches a running
//! sandbox when its env key is exported in `/etc/sandbox-persistent.sh`, so this
//! module builds the `sbx exec` commands that keep that file in sync with the
//! current `sbx secret ls` inventory.

use super::GLOBAL_SCOPE;
use super::secrets::{Secret, fetch_custom_secrets_for, shell_double_quoted};
use super::workers::JobResult;
use super::{PendingCommand, commands::stderr_detail};

/// The guest file that shells source when they start.
pub(super) const PERSIST_FILE: &str = "/etc/sandbox-persistent.sh";

/// One env key and the placeholder the sandbox should see for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CustomEnv {
    pub(super) key: String,
    pub(super) value: String,
}

impl CustomEnv {
    pub(super) fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// The placeholders that apply to one sandbox. Global custom secrets cover
/// every sandbox; a sandbox-scoped row wins when both scopes define one key.
/// Rows without a placeholder cannot be exported and are skipped.
pub(super) fn custom_envs(secrets: &[Secret], sandbox: &str) -> Vec<CustomEnv> {
    let mut envs: Vec<CustomEnv> = Vec::new();
    for scope in [GLOBAL_SCOPE, sandbox] {
        for secret in secrets
            .iter()
            .filter(|secret| secret.scope == scope && secret.is_custom())
        {
            let (Some(key), Some(placeholder)) = (secret.env_key(), secret.placeholder.as_deref())
            else {
                continue;
            };
            if key.is_empty() || placeholder.is_empty() {
                continue;
            }
            match envs.iter_mut().find(|env| env.key == key) {
                Some(env) => env.value = placeholder.to_owned(),
                None => envs.push(CustomEnv::new(key, placeholder)),
            }
        }
    }
    envs
}

/// Escape a key for use in the `sed` address that removes old exports.
fn regex_word(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        if matches!(
            character,
            '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn address(keys: &[String]) -> String {
    if keys.len() == 1 {
        format!("^export {}=", regex_word(&keys[0]))
    } else {
        let alternation = keys
            .iter()
            .map(|key| regex_word(key))
            .collect::<Vec<_>>()
            .join("\\|");
        format!("^export \\({alternation}\\)=")
    }
}

/// `sed -i` creates its replacement next to the input file. `/etc` is not
/// writable by the sandbox user, so that fails with "couldn't open temporary
/// file ... Permission denied" even though the persistent file itself is
/// writable. Rewrite through a temp file in `/tmp` instead: this also leaves
/// the file owned by the sandbox user, so manual `echo >>` still works.
fn rewrite_prefix(remove_keys: &[String]) -> String {
    format!(
        "tmp=$(mktemp /tmp/sbx-env.XXXXXX) && sed \"/{}/d\" {PERSIST_FILE} > \"$tmp\" && cat \"$tmp\" > {PERSIST_FILE}",
        address(remove_keys)
    )
}

fn exec_command(sandbox: &str, script: &str) -> PendingCommand {
    PendingCommand::new("sbx", &["exec", sandbox, "bash", "-c", script])
}

/// `sbx exec <sandbox> bash -c 'sed ... > "$tmp" && cat ... && printf ... >> /etc/sandbox-persistent.sh'`.
///
/// `remove_keys` covers both the keys being written now and the keys written by
/// earlier syncs, so deleting a custom secret also drops its stale export.
/// Empty keys still remove the old lines; the `printf` part is then omitted.
pub(super) fn persist_envs_command(
    sandbox: &str,
    remove_keys: &[String],
    envs: &[CustomEnv],
) -> Option<PendingCommand> {
    if remove_keys.is_empty() && envs.is_empty() {
        return None;
    }
    let mut script = if remove_keys.is_empty() {
        String::new()
    } else {
        rewrite_prefix(remove_keys)
    };
    if !envs.is_empty() {
        if !script.is_empty() {
            script.push_str(" && ");
        }
        script.push_str("printf \"%s\\n\"");
        for env in envs {
            script.push_str(&format!(
                " \"export {}=\\\"{}\\\"\"",
                shell_double_quoted(&env.key),
                shell_double_quoted(&env.value)
            ));
        }
        script.push_str(&format!(" >> {PERSIST_FILE}"));
    }
    if !remove_keys.is_empty() {
        script.push_str(" && rm -f \"$tmp\"");
    }
    Some(exec_command(sandbox, &script))
}

/// The single-key form used right after the dialog sets one custom secret.
pub(super) fn persist_env_command(sandbox: &str, env: &CustomEnv) -> PendingCommand {
    let script = format!(
        "{} && echo \"export {}={}\" >> {} && rm -f \"$tmp\"",
        rewrite_prefix(&[env.key.clone()]),
        shell_double_quoted(&env.key),
        shell_double_quoted(&env.value),
        PERSIST_FILE
    );
    exec_command(sandbox, &script)
}

/// A running sandbox only picks up the rewritten file once it is sourced.
pub(super) fn source_env_command(sandbox: &str) -> PendingCommand {
    let script = format!("source {PERSIST_FILE}");
    PendingCommand::new("sbx", &["exec", sandbox, "bash", "-c", script.as_str()])
}

#[cfg_attr(test, allow(dead_code))] // Only production workers run the commands.
fn run_all(commands: &[PendingCommand]) -> Result<(), String> {
    for command in commands {
        let output = command.run().map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "{}: {}",
                command.preview(),
                stderr_detail(&output, "sbx exec failed")
            ));
        }
    }
    Ok(())
}

/// Keep the generated command spellings on the result: they are both a useful
/// diagnostic and the thing tests can assert without shelling out.
#[cfg_attr(test, allow(dead_code))]
fn finished(
    sandbox: String,
    commands: Vec<PendingCommand>,
    result: Result<Vec<CustomEnv>, String>,
) -> JobResult {
    let previews = commands.iter().map(PendingCommand::preview).collect();
    JobResult::SandboxEnvSynced {
        sandbox,
        commands: previews,
        result,
    }
}

/// Run one already-built set of env commands.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn run_env_commands(
    sandbox: String,
    commands: Vec<PendingCommand>,
    envs: Vec<CustomEnv>,
) -> JobResult {
    let result = run_all(&commands).map(|()| envs);
    finished(sandbox, commands, result)
}

/// Re-read one sandbox's secrets, then write and source its persistent env.
/// Running sandboxes are sourced immediately; stopped ones only get the file
/// so the values are there the next time they start.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn sync_job(
    sandbox: String,
    previously_managed: Vec<String>,
    running: bool,
) -> JobResult {
    let result = (|| -> Result<(Vec<PendingCommand>, Vec<CustomEnv>), String> {
        let secrets = fetch_custom_secrets_for(&sandbox)?;
        let envs = custom_envs(&secrets, &sandbox);
        let mut keys = previously_managed;
        keys.extend(envs.iter().map(|env| env.key.clone()));
        keys.sort();
        keys.dedup();

        let mut commands = Vec::new();
        if let Some(command) = persist_envs_command(&sandbox, &keys, &envs) {
            commands.push(command);
        }
        if running {
            commands.push(source_env_command(&sandbox));
        }
        run_all(&commands)?;
        Ok((commands, envs))
    })();

    match result {
        Ok((commands, envs)) => finished(sandbox, commands, Ok(envs)),
        Err(error) => JobResult::SandboxEnvSynced {
            sandbox,
            commands: Vec::new(),
            result: Err(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::secrets::Secret;

    fn custom(scope: &str, key: &str, placeholder: Option<&str>) -> Secret {
        let mut secret = Secret::custom(scope, key, Vec::<String>::new());
        if let Some(placeholder) = placeholder {
            secret = secret.with_placeholder(placeholder);
        }
        secret
    }

    #[test]
    fn custom_envs_use_placeholders_and_let_scoped_rows_win() {
        let secrets = vec![
            custom(GLOBAL_SCOPE, "API_KEY", Some("sbx-cs-global")),
            custom("alpha", "API_KEY", Some("sbx-cs-alpha")),
            custom("alpha", "DEBUG", None),
            custom("beta", "OTHER", Some("sbx-cs-beta")),
        ];

        assert_eq!(
            custom_envs(&secrets, "alpha"),
            [CustomEnv::new("API_KEY", "sbx-cs-alpha")]
        );
        assert_eq!(
            custom_envs(&secrets, "beta"),
            [
                CustomEnv::new("API_KEY", "sbx-cs-global"),
                CustomEnv::new("OTHER", "sbx-cs-beta"),
            ]
        );
    }

    #[test]
    fn the_single_env_command_matches_the_documented_shell_command() {
        let command = persist_env_command(
            "alpha",
            &CustomEnv::new("INTERNAL_API_URL", "https://example.com"),
        );
        assert_eq!(
            command.preview(),
            r#"sbx exec alpha bash -c 'tmp=$(mktemp /tmp/sbx-env.XXXXXX) && sed "/^export INTERNAL_API_URL=/d" /etc/sandbox-persistent.sh > "$tmp" && cat "$tmp" > /etc/sandbox-persistent.sh && echo "export INTERNAL_API_URL=https://example.com" >> /etc/sandbox-persistent.sh && rm -f "$tmp"'"#
        );
    }

    #[test]
    fn the_bulk_command_removes_old_exports_and_writes_every_placeholder() {
        let envs = vec![
            CustomEnv::new("INTERNAL_API_URL", "https://example.com"),
            CustomEnv::new("API_KEY", "your-secret-key"),
            CustomEnv::new("DEBUG", "true"),
        ];
        let keys: Vec<String> = envs.iter().map(|env| env.key.clone()).collect();
        let command = persist_envs_command("alpha", &keys, &envs).unwrap();

        assert_eq!(
            command.preview(),
            concat!(
                r##"sbx exec alpha bash -c 'tmp=$(mktemp /tmp/sbx-env.XXXXXX) && "##,
                r##"sed "/^export \(INTERNAL_API_URL\|API_KEY\|DEBUG\)=/d" /etc/sandbox-persistent.sh > "$tmp" && "##,
                r##"cat "$tmp" > /etc/sandbox-persistent.sh && "##,
                r##"printf "%s\n" "export INTERNAL_API_URL=\"https://example.com\"" "##,
                r##""export API_KEY=\"your-secret-key\"" "export DEBUG=\"true\"" "##,
                r##">> /etc/sandbox-persistent.sh && rm -f "$tmp"'"##,
            )
        );
    }

    #[test]
    fn a_deleted_key_is_removed_without_an_empty_printf() {
        let command = persist_envs_command("alpha", &["OLD_KEY".to_owned()], &[]).unwrap();
        assert_eq!(
            command.preview(),
            r#"sbx exec alpha bash -c 'tmp=$(mktemp /tmp/sbx-env.XXXXXX) && sed "/^export OLD_KEY=/d" /etc/sandbox-persistent.sh > "$tmp" && cat "$tmp" > /etc/sandbox-persistent.sh && rm -f "$tmp"'"#
        );
        assert!(persist_envs_command("alpha", &[], &[]).is_none());
    }

    #[test]
    fn source_command_reloads_the_file_in_the_running_sandbox() {
        assert_eq!(
            source_env_command("alpha").preview(),
            "sbx exec alpha bash -c 'source /etc/sandbox-persistent.sh'"
        );
    }

    #[test]
    fn shell_metacharacters_in_a_placeholder_stay_inside_the_quoted_value() {
        let command =
            persist_env_command("alpha", &CustomEnv::new("API_KEY", "say \"hi\" $HOME `id`"));
        assert!(command.preview().contains(r#"\"hi\" \$HOME \`id\`"#));
    }
}
