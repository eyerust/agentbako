use std::collections::BTreeSet;

use agentbako::{
    agent::Agent,
    check::{Answer, Missing, Project, answer, field, missing},
    choices::{Choices, Git, Profile, Workflow},
    instructions::{Layer, layers, rules, write},
};

fn choose(profile: Profile, workflow: Workflow) -> Vec<Layer> {
    let name = "demo".parse().unwrap();
    layers(&name, &Choices { profile, workflow, git: Git::None, kvm: false, gpu: false })
}

/// What an agent answers that sees all rules and skills of these layers.
fn perfect_answer(layers: &[Layer]) -> String {
    let rules = rules(layers);
    let end = rules.lines().last().unwrap();
    let skills = layers.iter().flat_map(|it| it.skills);
    skills.fold(format!("{rules}last: {end}\n"), |answer, it| answer + &answer_for(it.text))
}

fn answer_for(skill: &str) -> String {
    format!("skill: {}: {}\n", field(skill, "name"), field(skill, "description"))
}

const RELEASE: &str = "---\nname: release\ndescription: Publish a new version.\n---\n";

#[test]
fn without_a_workflow_agents_still_learn_about_the_box_and_its_programs() {
    let rules = rules(&choose(Profile::Gtk, Workflow::None));

    assert!(rules.contains("# The box") && rules.contains("agentbako enter demo"));
    assert!(rules.contains("# Programs"));
    assert!(rules.contains("# GTK development"));
    assert!(!rules.contains("# Software development"));
}

#[test]
fn a_workflow_brings_its_rules_and_skills_next_to_those_of_the_profile() {
    let folder = tempfile::tempdir().unwrap();
    write(folder.path(), &choose(Profile::Base, Workflow::Software)).unwrap();

    let rules = std::fs::read_to_string(folder.path().join("AGENTS.md")).unwrap();
    assert!(rules.contains("# The box") && rules.contains("# Software development"));
    assert!(folder.path().join("skills/use-browser/SKILL.md").exists());
    assert!(folder.path().join("skills/review-change/SKILL.md").exists());
}

#[test]
fn a_skill_that_a_new_version_dropped_disappears_at_the_next_start() {
    let folder = tempfile::tempdir().unwrap();
    write(folder.path(), &choose(Profile::Gtk, Workflow::Software)).unwrap();
    write(folder.path(), &choose(Profile::Base, Workflow::Software)).unwrap();

    assert!(!folder.path().join("skills/check-gtk-app").exists());
}

#[test]
fn no_two_shared_skills_have_the_same_name() {
    let layers = choose(Profile::Gtk, Workflow::Software);
    let names: Vec<_> = layers.iter().flat_map(|it| it.skills).map(|it| it.name).collect();
    assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
}

#[test]
fn an_agent_that_sees_everything_passes_the_check() {
    let layers = choose(Profile::Gtk, Workflow::Software);
    let project = Project { rules: "# Project\n".into(), skills: vec![RELEASE.into()] };
    let answer = perfect_answer(&layers) + "# Project\nlast: # Project\n" + &answer_for(RELEASE);

    assert_eq!(missing(&layers, &project, &Answer::Told(answer)), []);
}

#[test]
fn the_check_notices_an_agent_that_misses_everything_in_the_project() {
    let layers = choose(Profile::Base, Workflow::Software);
    let project = Project { rules: "# Project\n".into(), skills: vec![RELEASE.into()] };

    assert_eq!(
        missing(&layers, &project, &Answer::Told(perfect_answer(&layers))),
        [
            Missing::Rules { source: "project", heading: "# Project".into() },
            Missing::End { source: "project" },
            Missing::Skill("release".into()),
        ]
    );
}

/// Agents cut off instructions that are too long, so the first heading alone proves little.
#[test]
fn the_check_notices_rules_that_were_cut_off_near_the_end() {
    let layers = choose(Profile::Base, Workflow::Software);
    let answer = perfect_answer(&layers).replace("## 3 · Tools and records", "");

    assert_eq!(
        missing(&layers, &Project::default(), &Answer::Told(answer)),
        [Missing::Rules { source: "workflow", heading: "## 3 · Tools and records".into() }]
    );
}

/// The rules mention skills, so an agent knows some names without having loaded any skill.
#[test]
fn a_skill_counts_only_with_its_description() {
    let layers = choose(Profile::Base, Workflow::None);
    let answer = perfect_answer(&layers);
    let answer = answer.replace("Open web pages", "It is mentioned in my rules");

    assert_eq!(
        missing(&layers, &Project::default(), &Answer::Told(answer)),
        [Missing::Skill("use-browser".into())]
    );
}

#[test]
fn the_check_notices_a_project_file_that_ends_early() {
    let layers = choose(Profile::Base, Workflow::None);
    let project =
        Project { rules: "# Llamas\nFeed them.\nNever at night.\n".into(), skills: vec![] };
    let answer = perfect_answer(&layers) + "# Llamas\nlast: Feed them.\n";

    assert_eq!(
        missing(&layers, &project, &Answer::Told(answer)),
        [Missing::End { source: "project" }]
    );
}

/// Antigravity cuts files off at 24,000 bytes. Codex allows 32,768 together with the project's.
#[test]
fn shared_rules_leave_room_for_those_of_the_project() {
    assert!(rules(&choose(Profile::Gtk, Workflow::Software)).len() < 16_000);
}

#[test]
fn every_shared_skill_is_named_like_its_folder_and_describes_itself() {
    for skill in choose(Profile::Gtk, Workflow::Software).iter().flat_map(|it| it.skills) {
        assert_eq!(field(skill.text, "name"), skill.name);
        assert!(field(skill.text, "description").len() > 40);
    }
}

#[test]
fn a_description_is_read_as_yaml_means_it() {
    let skill = |description| format!("---\nname: release\ndescription: {description}\n---\n");
    let same = [
        r#""Run \"check\", don't guess.""#,
        "'Run \"check\", don''t guess.'",
        ">\n\n  Run \"check\", don't guess.\n  Then rest.",
    ];
    for description in same {
        assert_eq!(field(&skill(description), "description"), "Run \"check\", don't guess.");
    }
}

#[test]
fn a_skill_without_a_description_cannot_pass() {
    let layers = choose(Profile::Base, Workflow::None);
    let project = Project { rules: String::new(), skills: vec!["---\nname: bare\n---\n".into()] };
    let answer = perfect_answer(&layers) + "skill: bare: whatever\n";
    assert_eq!(missing(&layers, &project, &Answer::Told(answer)), [Missing::Skill("bare".into())]);
}

#[test]
fn comments_in_code_blocks_are_not_headings() {
    let layers = choose(Profile::Base, Workflow::None);
    let rules = "# Llamas\n````markdown\n```bash\n# a comment\n```\n# another\n````\n## Food\n";
    let project = Project { rules: rules.into(), skills: vec![] };
    let answer = perfect_answer(&layers) + "# Llamas\n## Food\nlast: ## Food\n";
    assert_eq!(missing(&layers, &project, &Answer::Told(answer)), []);
}

#[test]
fn codex_is_judged_by_what_it_gives_to_its_model() {
    let layers = choose(Profile::Base, Workflow::Software);
    let entry = |skill: &str| {
        let description = field(skill, "description");
        format!("- {}: {description} (file: r0/x/SKILL.md)\n", field(skill, "name"))
    };
    let skills = layers.iter().flat_map(|it| it.skills);
    let skills = skills
        .fold("<skills_instructions>\n### Available skills\n".to_owned(), |all, it| {
            all + &entry(it.text)
        });
    // It documents its skill, and ends like an earlier part of itself.
    let project = Project {
        rules: format!(
            "# Project\n### Available skills\n{}```\none\n```\nMore\n```\ntwo\n```\n",
            entry(RELEASE)
        ),
        skills: vec![RELEASE.into()],
    };
    let seen = |skills: &str, project_rules: &str| {
        let printed = serde_json::json!([
            { "role": "developer", "content": [{ "text": skills }] },
            { "role": "user", "content": [{ "text": rules(&layers) }, { "text": project_rules }] },
        ]);
        missing(&layers, &project, &answer(Agent::Codex, &printed.to_string()).unwrap())
    };

    let all_skills = skills.clone() + &entry(RELEASE);
    assert_eq!(seen(&all_skills, &project.rules), []);
    assert_eq!(seen(&skills, &project.rules), [Missing::Skill("release".into())]);
    let cut_off = project.rules.trim_end().strip_suffix("two\n```").unwrap();
    assert_eq!(seen(&all_skills, cut_off), [Missing::End { source: "project" }]);
    // Names alone, as Codex gives them by default.
    let every_skill = layers.iter().flat_map(|it| it.skills).count() + project.skills.len();
    let names_alone = seen("<skills_instructions>\n- release: (file: x)", &project.rules);
    assert_eq!(names_alone.len(), every_skill);
}

#[test]
fn an_answer_that_antigravity_looked_up_does_not_count() {
    let response = r##"{"event":"result","result":{"response":"# The box"}}"##;
    let told = answer(Agent::Antigravity, response).unwrap();
    assert!(matches!(told, Answer::Told(text) if text == "# The box"));

    let tool = r#"{"event":"step_update","step_update":{"step_type":"tool","state":"DONE"}}"#;
    assert!(answer(Agent::Antigravity, &format!("{tool}\n{response}")).is_err());
}
