//! One test, because it changes the environment of its process.

use std::{env, fs};

use agentbako::git::{find_owners, read};

#[test]
fn identities_are_found_through_the_files_that_the_global_one_includes() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    // SAFETY: nothing else runs in this process.
    unsafe {
        env::set_var("HOME", home);
        env::remove_var("XDG_CONFIG_HOME");
        env::remove_var("GIT_CONFIG_GLOBAL");
        // The machine may have an identity in /etc/gitconfig, as every box does.
        env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }
    let save = |path: &str, text: &str| {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    save(
        ".gitconfig",
        "[gpg]\nformat = ssh\n[core]\npager = cat\n
         [includeIf \"gitdir:~/Projects/Public/\"]\npath = ~/Projects/Public/.gitconfig
         [includeIf \"gitdir:~/Projects/Private/\"]\npath = ~/Projects/Private/.gitconfig
         [includeIf \"gitdir:/opt/\"]\npath = ~/Projects/Private/.gitconfig
         [includeIf \"gitdir:~/gone/\"]\npath = ~/gone/.gitconfig
         [include]\npath = aliases\n",
    );
    save("Projects/Public/.gitconfig", "[user]\nname = Public Me\nemail = me@public.example\n");
    save(
        "Projects/Private/.gitconfig",
        "[user]\nname = Private Me\nemail = me@private.example\nsigningkey = ~/.ssh/private.pub\n",
    );
    save("aliases", "[alias]\nst = status\n");

    let owners = find_owners(home).unwrap();

    let found: Vec<_> = owners
        .iter()
        .map(|it| (it.identity.email.as_str(), it.key.as_ref().map(|key| key.format.as_str())))
        .collect();
    // The private file is included twice. The global one and the aliases hold no identity.
    assert_eq!(found, [("me@public.example", None), ("me@private.example", Some("ssh"))]);

    // Where agentbako is called from does not matter, although Git would now include another file.
    let project = home.join("Projects/Private/project");
    fs::create_dir_all(&project).unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .arg(&project)
            .output()
            .unwrap()
            .status
            .success()
    );
    env::set_current_dir(&project).unwrap();
    let public = read(&home.join("Projects/Public/.gitconfig")).unwrap();
    assert_eq!((public.identity.name.as_str(), public.key), ("Public Me", None));

    assert!(read(&home.join("gone/.gitconfig")).is_err());
    // An empty file must not turn into the global identity.
    save("identity", "[user]\nname = Global \\\"Me\\\"\nemail = me@global.example\n");
    save(".gitconfig", "[include]\npath = identity\n");
    save("empty", "");
    assert!(read(&home.join("empty")).unwrap_err().to_string().contains("no Git identity"));
    // Git leaves out the quote at the end, so this is what commits will say.
    assert_eq!(read(&home.join("identity")).unwrap().identity.name, "Global \"Me");
    save(".gitconfig", "");

    save("half", "[user]\nname = Only a name\n");
    assert!(read(&home.join("half")).unwrap_err().to_string().contains("user.email"));
}
