// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Some commands print the command to go on with. It has to be one that can be
//! run the way it is printed, and the program is called `cavectl`.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn cavectl(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cavectl"));
    command
        .args(args)
        .env_remove("CAVE_SERVER")
        .env_remove("CAVE_TOKEN");
    command
}

/// What follows `cavectl ` in `text`, up to the end of the line or of the
/// quoted command. `daemon start|stop` is `daemon start` and `daemon stop`.
fn commands_in(text: &str) -> Vec<Vec<&str>> {
    let mut commands = Vec::new();
    for rest in text.split("cavectl ").skip(1) {
        let command = rest.split(['\n', '`']).next().unwrap();
        let (words, choice) = command.trim_end().rsplit_once(' ').unwrap();
        for last in choice.split('|') {
            commands.push(words.split(' ').chain([last]).collect());
        }
    }
    commands
}

#[test]
fn a_command_that_is_printed_is_one_that_exists() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hints");
    std::fs::create_dir_all(&dir).unwrap();
    let daemon = dir.join("cave-local-llm-daemon");
    std::fs::write(&daemon, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o755)).unwrap();

    for (args, commands) in [
        (&["parity", "init", "--upstream", "org/repo"][..], 1),
        (&["local-llm", "status"], 4),
        (&["local-llm", "queue"], 1),
        (&["local-llm", "daemon", "start"], 1),
    ] {
        let output = cavectl(args)
            .current_dir(&dir)
            .env("PATH", &dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        let printed = String::from_utf8(output.stdout).unwrap();
        let named = commands_in(&printed);
        assert_eq!(named.len(), commands, "{printed}");
        for command in named {
            let help = cavectl(&command).arg("--help").output().unwrap();
            assert!(help.status.success(), "cavectl {command:?}");
        }
    }
}

/// The kubelet takes its pods from the apiserver, so there is no command that
/// gives it one or takes one away.
#[test]
fn the_commands_for_the_kubelet_are_those_it_can_answer() {
    let output = cavectl(&["kubelet", "--help"]).output().unwrap();
    let help = String::from_utf8(output.stdout).unwrap();
    let commands = help.lines().skip_while(|line| *line != "Commands:").skip(1);
    let commands = commands.map_while(|line| line.split_whitespace().next());
    let commands: Vec<&str> = commands.collect();
    assert_eq!(commands, ["status", "pods", "health", "help"]);
}
