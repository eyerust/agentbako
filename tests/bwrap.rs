//! The replacement for bubblewrap in GTK boxes, with a stand-in for the real one.

use std::process::Command;

/// What the real bubblewrap would get. `file` arrives through `--args`.
fn passed_on(arguments: &str, file: &str) -> String {
    let script = format!(
        r#"folder=$(mktemp -d); trap 'rm -r $folder' EXIT
        printf '#!/bin/bash\necho "$@"; [ "$1" = --args ] && tr "\\0" " " <&"$2"' > $folder/real
        chmod 755 $folder/real; sed "s#/usr/bin/bwrap.real#$folder/real#" profiles/gtk/bwrap > $folder/bwrap
        printf -- '{file}' > $folder/arguments
        python3 $folder/bwrap {arguments} 5< $folder/arguments"#
    );
    let output = Command::new("bash").args(["-uc", &script]).output().unwrap();
    assert!(output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn what_a_box_forbids_is_replaced_by_what_it_allows() {
    let given = "--unshare-pid --disable-userns --proc /proc --dev /dev --remount-ro / \
                 --ro-bind-try /proc/self/ns/user /run/.userns --ro-bind-data 7 /file true";
    assert_eq!(
        passed_on(given, ""),
        "--bind /proc /proc --dev-bind /dev /dev --bind-data 7 /file true"
    );
}

#[test]
fn runtimes_and_projects_stay_read_only() {
    let given =
        "--ro-bind /home/agent/runtime /usr --ro-bind /usr /host --ro-bind /run/x /etc/x true";
    let expected =
        "--ro-bind /home/agent/runtime /usr --ro-bind /usr /host --bind /run/x /etc/x true";
    assert_eq!(passed_on(given, ""), expected);
}

#[test]
fn arguments_from_a_file_are_replaced_and_those_of_the_program_are_not() {
    let printed = passed_on("--args 5 -- program --proc /proc", r"--dev\0/dev\0--unshare-pid");
    let (arguments, file) = printed.split_once('\n').unwrap();
    assert!(arguments.ends_with("-- program --proc /proc"), "{printed}");
    assert_eq!(file.trim(), "--dev-bind /dev /dev");
}

#[test]
fn a_graphics_card_is_not_mounted_over_itself() {
    let given =
        "--dev /dev --dev-bind /dev/nvidiactl /dev/nvidiactl --dev-bind-try /dev/dri /dev/dri true";
    assert_eq!(passed_on(given, ""), "--dev-bind /dev /dev true");
}
