use agentbako::doctor::{
    Finding, Fix, Step,
    Verdict::{self, Blocks, Hint, Outdated, Warning},
    questions, that_block,
};

fn finding(verdict: Verdict, command: &str, stops_other_containers: bool) -> Finding {
    let fix = Fix { steps: vec![Step::Run(vec![command.into()])], stops_other_containers };
    Finding { verdict, text: String::new(), fix: Some(fix) }
}

#[test]
fn create_stays_silent_about_anything_that_does_not_stop_boxes_from_working() {
    let findings = vec![finding(Warning, "path", false), finding(Hint, "linger", false)];
    assert!(that_block(findings).is_empty());
}

#[test]
fn a_fix_that_stops_other_containers_gets_its_own_question_and_hints_get_none() {
    let ids = finding(Blocks, "migrate", true);
    let path = finding(Warning, "path", false);
    let boot = finding(Hint, "linger", false);

    let asked = questions(vec![ids.clone(), path.clone(), boot]);

    assert_eq!(asked, [path.fix.unwrap(), ids.fix.unwrap()]);
}

#[test]
fn create_asks_to_restart_services_that_run_an_old_version() {
    let old = finding(Outdated, "restart", false);
    let findings = that_block(vec![old.clone(), finding(Warning, "path", false)]);
    assert_eq!(questions(findings), [old.fix.unwrap()]);
}
