use crate::commands::command::CliCommand;
use crate::ui::hook_display;
use anyhow::{Result, anyhow};
use clap::Parser;
use fisherman_core::Context;
use fisherman_core::GitHook;
use fisherman_core::RuleResult;
use std::path::PathBuf;

#[derive(Debug, Parser)]
pub struct HandleCommand {
    /// The hook to handle
    #[arg(value_enum)]
    hook: GitHook,
    /// The commit message file path
    message: Option<String>,
}

impl CliCommand for HandleCommand {
    async fn exec(&self, context: &mut impl Context) -> Result<()> {
        if let Some(message) = &self.message {
            context.set_commit_msg_path(PathBuf::from(message));
        }

        let config = context.configuration();
        println!("{}", hook_display(&self.hook, config.files.clone()));

        let Some(rules) = config.hooks.get(&self.hook) else {
            println!("No rules found for hook {}", self.hook);
            return Ok(());
        };

        let mut failed = false;
        for rule in rules {
            // A rule that errors (bad template, missing binary) is reported as that
            // rule's failure, so the remaining rules still run and get printed.
            let result = rule
                .check_rule(context)
                .await
                .unwrap_or_else(|err| RuleResult::Failure {
                    name: rule.rule.typetag_name().into(),
                    message: format!("{err:#}"),
                });

            match result {
                RuleResult::Success { name, output } => {
                    println!("{name} executed successfully");
                    if let Some(value) = output
                        && !value.is_empty()
                    {
                        println!("{value}");
                    }
                }
                RuleResult::Failure { message, name } => {
                    failed = true;
                    eprintln!("{name}: {message}");
                }
                RuleResult::Skipped { name } => {
                    println!("{name}: skipped");
                }
            }
        }

        if failed {
            return Err(anyhow!("Hook failed"));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use fisherman_core::MockContext;
    use fisherman_core::Rule;
    use fisherman_core::{Configuration, RuleContext};
    use serde::{Deserialize, Serialize};
    use std::fmt::Display;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Serialize, Deserialize)]
    struct FakeRule {
        success: bool,
    }

    impl FakeRule {
        fn new(success: bool) -> Self {
            Self { success }
        }
    }

    impl Display for FakeRule {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "FakeRule")
        }
    }

    #[async_trait]
    impl Rule for FakeRule {
        async fn check(&self, _: &dyn Context) -> Result<RuleResult> {
            match self.success {
                true => Ok(RuleResult::Success {
                    name: "FakeRule".into(),
                    output: None,
                }),
                false => Ok(RuleResult::Failure {
                    name: "FakeRule".into(),
                    message: "FakeRule failed".into(),
                }),
            }
        }

        fn typetag_name(&self) -> &'static str {
            todo!()
        }

        fn typetag_deserialize(&self) {
            todo!()
        }
    }

    #[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
    enum Outcome {
        #[default]
        Pass,
        Fail,
        Error,
    }

    /// Records which rules ran, in the order they ran.
    #[derive(Debug, Default, Serialize, Deserialize)]
    struct TrackedRule {
        name: String,
        outcome: Outcome,
        #[serde(skip)]
        executed: Arc<Mutex<Vec<String>>>,
    }

    impl Display for TrackedRule {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "TrackedRule({})", self.name)
        }
    }

    #[async_trait]
    impl Rule for TrackedRule {
        async fn check(&self, _: &dyn Context) -> Result<RuleResult> {
            self.executed
                .lock()
                .expect("tracker poisoned")
                .push(self.name.clone());

            match self.outcome {
                Outcome::Pass => Ok(RuleResult::Success {
                    name: self.name.clone(),
                    output: None,
                }),
                Outcome::Fail => Ok(RuleResult::Failure {
                    name: self.name.clone(),
                    message: "failed".into(),
                }),
                Outcome::Error => Err(anyhow!("boom")),
            }
        }

        fn typetag_name(&self) -> &'static str {
            "tracked"
        }

        fn typetag_deserialize(&self) {
            todo!()
        }
    }

    fn tracked_context(
        specs: &'static [(&'static str, Outcome)],
        executed: Arc<Mutex<Vec<String>>>,
    ) -> MockContext {
        let mut context = MockContext::new();
        context.expect_configuration().returning(move || {
            let mut config = Configuration {
                hooks: Default::default(),
                extract: vec![],
                files: vec![],
            };

            config.hooks.insert(
                GitHook::PreCommit,
                specs
                    .iter()
                    .map(|(name, outcome)| RuleContext {
                        when: None,
                        extract: None,
                        rule: Box::new(TrackedRule {
                            name: (*name).to_string(),
                            outcome: *outcome,
                            executed: executed.clone(),
                        }),
                    })
                    .collect(),
            );

            Arc::new(config)
        });

        context
    }

    fn handle_pre_commit() -> HandleCommand {
        HandleCommand {
            hook: GitHook::PreCommit,
            message: None,
        }
    }

    #[tokio::test]
    async fn runs_rules_in_config_order() {
        let executed = Arc::new(Mutex::new(Vec::new()));
        let mut context = tracked_context(
            &[
                ("first", Outcome::Pass),
                ("second", Outcome::Pass),
                ("third", Outcome::Pass),
            ],
            executed.clone(),
        );

        assert!(handle_pre_commit().exec(&mut context).await.is_ok());
        assert_eq!(*executed.lock().unwrap(), vec!["first", "second", "third"]);
    }

    #[tokio::test]
    async fn erroring_rule_fails_the_hook_but_later_rules_still_run() {
        let executed = Arc::new(Mutex::new(Vec::new()));
        let mut context = tracked_context(
            &[
                ("first", Outcome::Fail),
                ("second", Outcome::Error),
                ("third", Outcome::Pass),
            ],
            executed.clone(),
        );

        let result = handle_pre_commit().exec(&mut context).await;

        assert_eq!(result.unwrap_err().to_string(), "Hook failed");
        assert_eq!(*executed.lock().unwrap(), vec!["first", "second", "third"]);
    }

    #[tokio::test]
    async fn test_run() {
        let command = HandleCommand {
            hook: GitHook::PreCommit,
            message: None,
        };

        let mut context = MockContext::new();
        context
            .expect_extend()
            .returning(|_| Ok(Box::new(MockContext::new()) as Box<dyn Context>));
        context.expect_configuration().returning(move || {
            let mut config = Configuration {
                hooks: Default::default(),
                extract: vec![],
                files: vec![],
            };

            config.hooks.insert(
                GitHook::PreCommit,
                vec![RuleContext {
                    when: None,
                    extract: None,
                    rule: Box::new(FakeRule::new(true)),
                }],
            );

            Arc::new(config)
        });

        let result = command.exec(&mut context).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_run_with_message() {
        let command = HandleCommand {
            hook: GitHook::PreCommit,
            message: None,
        };

        let mut context = MockContext::new();
        context
            .expect_extend()
            .returning(|_| Ok(Box::new(MockContext::new()) as Box<dyn Context>));
        context.expect_configuration().returning(move || {
            let mut config = Configuration {
                hooks: Default::default(),
                extract: vec![],
                files: vec![],
            };

            config.hooks.insert(
                GitHook::PreCommit,
                vec![RuleContext {
                    when: None,
                    extract: None,
                    rule: Box::new(FakeRule::new(false)),
                }],
            );

            Arc::new(config)
        });

        let result = command.exec(&mut context).await;

        assert!(result.is_err());
    }
}
