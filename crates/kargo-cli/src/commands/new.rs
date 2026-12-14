use std::io::IsTerminal;
use std::path::Path;

use dialoguer::{Input, Select};
use miette::Result;

use kargo_core::defaults::DEFAULT_KOTLIN_VERSION;
use kargo_core::manifest::package_name_problem;
use kargo_core::template;
use kargo_util::errors::KargoError;

/// The template a bare `kargo new <name>` scaffolds, and where the picker starts.
const DEFAULT_TEMPLATE: &str = "jvm";

/// The forms that work, for the error a missing name produces.
const USAGE: &str = "kargo new <name> [--template <template>]";

/// What to scaffold, once the arguments and the prompts agree on it.
struct Choice {
    name: String,
    template: String,
}

pub async fn exec(name: Option<&str>, template: Option<&str>) -> Result<()> {
    let registry = template::Registry::new()?;
    let choice = match chosen(name, template) {
        Some(choice) => choice,
        None => ask(&registry, template)?,
    };

    let project_dir = Path::new(&choice.name);
    if project_dir.exists() {
        return Err(KargoError::AlreadyExists {
            what: format!("Directory `{}`", choice.name),
        }
        .into());
    }

    let tmpl = registry
        .get(&choice.template)
        .ok_or_else(|| KargoError::UnknownTemplate {
            name: choice.template.clone(),
            available: registry.names().join(", "),
        })?;

    std::fs::create_dir_all(project_dir).map_err(KargoError::Io)?;

    let ctx = template::Context::new(&choice.name, DEFAULT_KOTLIN_VERSION);
    tmpl.render(project_dir, &ctx)?;

    // Not the success line: post_scaffold runs after this and closes the command.
    kargo_util::ui::status("Created", &format!("{} project `{}`", choice.template, choice.name));

    kargo_ops::ops_setup::post_scaffold(project_dir).await;

    Ok(())
}

// A pipe or a CI job has no one to answer, and scaffolding the default under a
// guessed name would be worse than saying what is missing.
fn chosen(name: Option<&str>, template: Option<&str>) -> Option<Choice> {
    name.map(|name| Choice {
        name: name.to_string(),
        template: template.unwrap_or(DEFAULT_TEMPLATE).to_string(),
    })
}

// The prompt rejects what the manifest would: scaffolding a project whose
// `Kargo.toml` will not parse is a bad first five minutes.
#[expect(
    clippy::ptr_arg,
    reason = "dialoguer's `validate_with` takes `FnMut(&T)` with `T = String`, which `&str` does not satisfy"
)]
fn usable_name(typed: &String) -> std::result::Result<(), String> {
    package_name_problem(typed).map_or(Ok(()), Err)
}

fn no_terminal() -> KargoError {
    KargoError::Usage {
        message: "`kargo new` needs a project name when there is no terminal to ask".to_string(),
        help: USAGE.to_string(),
    }
}

fn ask(registry: &template::Registry, template: Option<&str>) -> Result<Choice> {
    if !std::io::stdin().is_terminal() {
        return Err(no_terminal().into());
    }

    let name = Input::<String>::new()
        .with_prompt("Project name")
        .validate_with(usable_name)
        .interact_text()
        .map_err(interrupted)?;

    let template = match template {
        Some(template) => template.to_string(),
        None => pick(registry)?,
    };

    Ok(Choice { name, template })
}

/// The rows the picker shows, in order, and the one it starts on.
struct Menu<'a> {
    templates: Vec<(&'a str, &'a str)>,
    start: usize,
}

impl<'a> Menu<'a> {
    fn of(registry: &'a template::Registry) -> Self {
        let templates = registry.list();
        let start = templates
            .iter()
            .position(|(name, _)| *name == DEFAULT_TEMPLATE)
            .unwrap_or(0);
        Self { templates, start }
    }

    fn labels(&self) -> Vec<String> {
        self.templates
            .iter()
            .map(|(name, description)| format!("{name:<8} {description}"))
            .collect()
    }

    fn name(&self, at: usize) -> String {
        self.templates
            .get(at)
            .map_or_else(|| DEFAULT_TEMPLATE.to_string(), |(name, _)| (*name).to_string())
    }
}

fn pick(registry: &template::Registry) -> Result<String> {
    let menu = Menu::of(registry);

    let at = Select::new()
        .with_prompt("Template")
        .items(menu.labels())
        .default(menu.start)
        .interact()
        .map_err(interrupted)?;

    Ok(menu.name(at))
}

fn interrupted(e: dialoguer::Error) -> KargoError {
    KargoError::Usage {
        message: format!("the prompt could not be read: {e}"),
        help: USAGE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> template::Registry {
        template::Registry::new().expect("the built-in templates parse")
    }

    #[test]
    fn the_default_template_is_one_the_registry_has() {
        assert!(
            registry().get(DEFAULT_TEMPLATE).is_some(),
            "`kargo new <name>` scaffolds {DEFAULT_TEMPLATE}, and the picker starts on it"
        );
    }

    #[test]
    fn a_name_on_the_command_line_asks_nothing() {
        let choice = chosen(Some("demo"), None).expect("a name is all that is needed");

        assert_eq!(choice.name, "demo");
        assert_eq!(
            choice.template, DEFAULT_TEMPLATE,
            "a bare `kargo new <name>` has to keep scaffolding what it always did"
        );
    }

    #[test]
    fn a_template_on_the_command_line_wins_over_the_default() {
        let choice = chosen(Some("demo"), Some("ktor")).expect("a name is all that is needed");

        assert_eq!(choice.template, "ktor");
    }

    #[test]
    fn no_name_is_what_sends_the_command_to_the_prompts() {
        assert!(
            chosen(None, Some("ktor")).is_none(),
            "a template without a name still leaves the name to ask for"
        );
    }

    #[test]
    fn the_name_prompt_rejects_what_the_manifest_would() {
        assert!(
            usable_name(&String::new()).is_err(),
            "an empty name is not a package name"
        );
        assert!(
            usable_name(&"my app".to_string()).is_err(),
            "a space is not allowed in a package name, and the prompt is where to say so"
        );
        assert!(usable_name(&"my-app_2".to_string()).is_ok());
    }

    #[test]
    fn the_picker_starts_on_the_default_template() {
        let registry = registry();
        let menu = Menu::of(&registry);

        assert_eq!(
            menu.name(menu.start),
            DEFAULT_TEMPLATE,
            "the start is found by name, so reordering the registry cannot move it"
        );
    }

    #[test]
    fn every_row_names_a_template_and_says_what_it_is() {
        let registry = registry();
        let menu = Menu::of(&registry);

        let labels = menu.labels();
        assert_eq!(labels.len(), registry.names().len(), "one row per template");
        for (at, label) in labels.iter().enumerate() {
            let name = menu.name(at);
            assert!(label.starts_with(&name), "the row has to lead with the name: {label}");
            assert!(
                label.trim_end().len() > name.len(),
                "a row with nothing but a name gives no reason to pick it: {label}"
            );
        }
    }

    #[test]
    fn a_row_outside_the_menu_falls_back_rather_than_panicking() {
        let registry = registry();
        let menu = Menu::of(&registry);

        assert_eq!(
            menu.name(menu.labels().len()),
            DEFAULT_TEMPLATE,
            "indexing the picker's answer must not be able to panic"
        );
    }

    #[test]
    fn a_prompt_that_could_not_be_read_says_which_and_why() {
        let cause = dialoguer::Error::IO(std::io::Error::other("the terminal went away"));

        let message = format!("{:?}", miette::Report::new(interrupted(cause)));

        assert!(
            message.contains("the terminal went away"),
            "an interrupted prompt has to carry what went wrong, not just that something did: {message}"
        );
    }

    #[test]
    fn a_missing_name_with_no_terminal_names_the_forms_that_work() {
        let message = format!("{:?}", miette::Report::new(no_terminal()));

        assert!(
            message.contains("kargo new"),
            "the error has to say how to invoke it: {message}"
        );
    }
}
