//! The program says what is wrong with its settings.

use std::{fs, process::Command};

fn check(name: &str, settings: &str) -> (bool, String) {
	start(name, settings, &["--check"])
}

fn start(name: &str, settings: &str, args: &[&str]) -> (bool, String) {
	let folder = std::env::temp_dir().join(format!("guild-runner-settings-{}-{name}", std::process::id()));
	fs::create_dir_all(&folder).unwrap();
	let path = folder.join("guild-runner.toml");
	fs::write(&path, settings).unwrap();
	let mut runner = Command::new(env!("CARGO_BIN_EXE_guild-runner"));
	let output = runner.args(args).arg("--settings").arg(path).env("CODEX_HOME", &folder).output().unwrap();
	fs::remove_dir_all(folder).unwrap();
	(output.status.success(), String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap())
}

const GOOD: &str = r#"
url = "http://127.0.0.1:1"
runtime = "rtm_01kd0000000000000000000000"
token_command = ["echo", "a-token-for-the-test"]
folder = "state"

[[agents]]
workspace = "wsp_01kd0000000000000000000000"
id = "one"
name = "One"
owner = "alice"
program = "codex"
"#;

const NYXID: &str = "[nyxid]\nissuer = \"http://127.0.0.1:1\"\nclient = \"runner\"\n";

#[test]
fn settings_are_checked_before_anything_starts() {
	let (works, said) = check("good", GOOD);
	// Nothing listens at the address, and it need not, because the settings leave nothing out.
	assert!(works && said.contains("`one` works in wsp_01kd0000000000000000000000"), "{said}");
	assert!(said.contains("Whether another agent has the same name is not known"), "{said}");
	let twice = "[[agents]]\nworkspace = \"wsp_01kd0000000000000000000000\"\nid = \"one\"\nname = \"Two\"\nowner = \"alice\"\nprogram = \"claude\"\n[[agents]]";
	for (name, from, to, why) in [
		("unknown", "folder =", "foldr =", "foldr"),
		("program", "\"codex\"", "\"other\"", "other"),
		("twice", "[[agents]]", twice, "twice"),
		("repository", "program =", "repository = \"nowhere\"\nprogram =", "not a Git repository"),
		("skills", "program =", "skills = \"nowhere\"\nprogram =", "nowhere, which is no folder"),
		("no model", "program =", "show_model = true\nprogram =", "`one` has show_model, so `model`"),
		(
			"no source",
			"token_command = [\"echo\", \"a-token-for-the-test\"]\n",
			"",
			"either `token_command` or `[nyxid]`",
		),
		("two sources", "[[agents]]", &format!("{NYXID}[[agents]]"), "either `token_command` or `[nyxid]`"),
		("token", "[\"echo\", \"a-token-for-the-test\"]", "[\"false\"]", "printed no token"),
	] {
		let (works, said) = check(name, &GOOD.replace(from, to));
		assert!(!works && said.contains(why), "{name}: {said}");
	}
	let signed_in = GOOD
		.replace("token_command = [\"echo\", \"a-token-for-the-test\"]\n", "")
		.replace("[[agents]]", &format!("{NYXID}[[agents]]"));
	let nobody = "nobody is signed in. Run `guild-runner sign-in --settings ";
	for (name, issuer, why) in [
		("one name", "\"http://127.0.0.1:1\"", nobody),
		("two names", "[\"http://127.0.0.1:1\", \"https://new.nyxid.test\"]", nobody),
		("no name", "[]", "`issuer` needs the address of NyxID"),
		("an empty name", "[\"http://127.0.0.1:1\", \"\"]", "must not be empty"),
		("a number", "7", "`issuer` is the address of NyxID, or a list"),
	] {
		let (works, said) =
			check(name, &signed_in.replace("\"http://127.0.0.1:1\"\nclient", &format!("{issuer}\nclient")));
		assert!(!works && said.contains(why), "{name}: {said}");
	}
}

#[test]
fn the_check_says_what_personal_settings_bring_in() {
	let claude = GOOD.replace("\"codex\"", "\"claude\"");
	let personal = |settings: &str| format!("{settings}personal_settings = true\n");
	let says = |name, settings: &str| {
		let (works, said) = check(name, settings);
		assert!(works, "{said}");
		said
	};
	assert!(!says("claude", &claude).contains("Claude Code"));
	let said = says("claude-personal", &personal(&claude));
	assert!(said.contains("Claude Code gets your personal settings from ") && said.contains("hooks"), "{said}");
	let said = says("codex-personal", &personal(GOOD));
	assert!(said.contains("Codex gets your personal settings from ") && said.contains("AGENTS.md"), "{said}");
	let own = |settings: &str| format!("{settings}skills = \".\"\n");
	assert!(says("no-skill", &own(&claude)).contains("It finds no skill in "));
	// Nobody signed in there.
	let said = says("codex", GOOD);
	assert!(said.contains("Codex finds no sign-in in ") && said.contains("codex/auth.json"), "{said}");
}

fn command_settings() -> String {
	let (agent, _) = GOOD.split_once("program = ").unwrap();
	format!("{agent}program = \"commands\"\n")
}

#[test]
fn commands_belong_to_one_agent_and_take_no_model_settings() {
	let settings = command_settings();
	let table = r#"
[agents.commands.full-tests]
run = ["echo", "all"]
[agents.commands.other]
run = ["./no-such-file"]
timeout_seconds = 86400
"#;
	let (works, said) = check("commands", &format!("{settings}access = \"read\"\n{table}"));
	assert!(works && said.contains("full-tests") && said.contains("other"), "{said}");
	assert_eq!(said.matches("not an executable file").count(), 1, "{said}");
	let list = |n| (0..n).map(|i| format!("[agents.commands.{i:056}]\nrun = [\"echo\"]\n")).collect::<String>();
	let (works, said) = check("most", &format!("{settings}{}", list(50)));
	assert!(works && said.matches("Command ").count() == 50, "{said}");
	let (works, said) = check("too-many", &format!("{settings}{}", list(51)));
	assert!(!works && said.contains("at most 50 commands"), "{said}");
	for field in [
		"model = \"m\"",
		"arguments = []",
		"sign_in_arguments = []",
		"skills = \".\"",
		"personal_settings = false",
		"instructions = \"\"",
	] {
		let (works, said) = check("refused", &format!("{settings}{field}\n{table}"));
		assert!(!works && said.contains(field.split_once(' ').unwrap().0), "{field}: {said}");
	}
	for (from, to) in [
		("86400", "0"),
		("86400", "86401"),
		("full-tests", "\"a b\""),
		("full-tests", &"a".repeat(57)),
		("[\"echo\", \"all\"]", "[]"),
		("\"echo\"", "\"\""),
	] {
		let (works, said) = check("wrong", &format!("{settings}{}", table.replace(from, to)));
		assert!(!works, "{from} to {to}: {said}");
	}
}

#[test]
fn a_commands_agent_needs_a_command() {
	let settings = command_settings();
	for args in [&["--check"][..], &[]] {
		let (works, said) = start("empty", &settings, args);
		assert!(!works && said.contains("at least one command"), "{said}");
	}
}

#[test]
fn a_kept_runner_checkout_needs_a_repository() {
	let settings = command_settings();
	let table = "[agents.commands.test]\nrun = [\"echo\"]\nfolder = \".\"\n";
	for checkout in ["checkout = \"runner\"", ""] {
		for args in [&["--check"][..], &[]] {
			let (works, said) = start("needs-repository", &format!("{settings}{table}{checkout}"), args);
			assert!(!works && said.contains("Set `repository`") && said.contains("test"), "{said}");
		}
	}
}

#[test]
fn a_check_looks_for_a_relative_program_in_the_command_folder() {
	let settings = command_settings();
	let table = "[agents.commands.test]\nrun = [\"../../scripts/check.sh\"]\ntimeout_seconds = 28800\n";
	let (works, said) = check("empty-folder", &format!("{settings}{table}"));
	assert!(works && said.contains("not an executable file"), "{said}");
	let table = format!(
		"[agents.commands.test]\nrun = [\"./check.sh\"]\nfolder = \"{}/../../scripts\"\ntimeout_seconds = 28800",
		env!("CARGO_MANIFEST_DIR")
	);
	let repository = format!("repository = \"{}/../..\"\n", env!("CARGO_MANIFEST_DIR"));
	for (checkout, repo) in [("runner", repository.as_str()), ("command", "")] {
		let (works, said) = check("kept-folder", &format!("{settings}{repo}{table}\ncheckout = \"{checkout}\""));
		assert!(works && said.contains("runs `./check.sh`"), "{said}");
	}
	let (works, _) = check("unknown-checkout", &format!("{settings}{table}\ncheckout = \"other\""));
	assert!(!works);
}
