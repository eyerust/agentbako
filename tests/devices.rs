//! A folder in place of the machine's `/`.

use agentbako::{
    choices::Choices,
    devices::{Device, Devices, Gap},
    doctor::Verdict,
};

mod machine_files;
use machine_files::MachineFiles;

const EVERYTHING: Choices = Choices { kvm: true, gpu: true, ..Choices::NONE };

#[test]
fn a_box_starts_without_a_gpu_that_broke_and_the_owner_learns_why() {
    let machine = MachineFiles::new();
    machine.device("dev/kvm", 0o666);
    machine.nvidia("620.85.02");
    machine.toolkit_description("610.10.01");

    let devices = Devices::under(machine.root());
    assert_eq!(devices.for_box(&EVERYTHING), ["/dev/kvm"]);
    let gaps = devices.gaps(&EVERYTHING, &["/dev/kvm".into()], true);
    let [Gap::Broken { device: Device::Gpu, reason }] = &gaps[..] else { panic!("{gaps:?}") };
    assert!(reason.contains("610.10.01") && reason.contains("620.85.02"), "{reason}");
}

#[test]
fn a_box_never_gets_the_node_that_controls_the_screen() {
    let machine = MachineFiles::new();
    machine.amd("dev/dri/card1", "dev/dri/renderD128");
    machine.device("dev/kfd", 0o666);

    let gpu = Devices::under(machine.root()).gpu;
    assert_eq!(gpu.ready, ["/dev/dri/renderD128", "/dev/kfd"]);
}

#[test]
fn a_device_that_only_the_owner_may_use_does_not_count() {
    let machine = MachineFiles::new();
    machine.device("dev/kvm", 0o660);
    let kvm = Devices::under(machine.root()).kvm;
    assert!(kvm.ready.is_empty() && kvm.broken.len() == 1);
}

#[test]
fn a_repaired_gpu_needs_a_restart_and_a_box_that_still_has_it_needs_nothing() {
    let machine = MachineFiles::new();
    machine.device("dev/kvm", 0o666);
    machine.nvidia("620.85.02");
    machine.toolkit_description("620.85.02");
    let gaps = |given: &[&str]| {
        let given: Vec<_> = given.iter().map(ToString::to_string).collect();
        Devices::under(machine.root()).gaps(&EVERYTHING, &given, true)
    };

    assert_eq!(gaps(&["/dev/kvm"]), [Gap::AfterRestart(Device::Gpu)]);
    // The driver was updated on disk, but the box runs with the old one.
    machine.toolkit_description("630.10.01");
    assert_eq!(gaps(&["/dev/kvm", "nvidia.com/gpu=all"]), []);
}

#[test]
fn one_broken_card_does_not_hide_a_working_one() {
    let machine = MachineFiles::new();
    machine.nvidia("620.85.02");
    machine.amd("dev/dri/card0", "dev/dri/renderD129");

    let gpu = Devices::under(machine.root()).gpu;
    assert_eq!(gpu.ready, ["/dev/dri/renderD129"]);
    assert_eq!(gpu.broken.len(), 1);
}

#[test]
fn a_switch_of_selinux_that_is_off_is_named_together_with_its_fix() {
    let machine = MachineFiles::new();
    machine.nvidia("620.85.02");
    machine.toolkit_description("620.85.02");
    machine.write("sys/fs/selinux/booleans/container_use_devices", "0 0");

    let gpu = Devices::under(machine.root()).gpu;
    assert!(gpu.ready.is_empty());
    let steps = &gpu.broken[0].fix.as_ref().unwrap().steps;
    assert_eq!(steps[0].to_string(), "sudo setsebool -P container_use_devices=true");
}

#[test]
fn a_card_that_was_taken_out_explains_why_its_box_does_not_start() {
    let machine = MachineFiles::new();
    machine.device("dev/kvm", 0o666);
    machine.amd("dev/dri/card0", "dev/dri/renderD128");
    let given = ["/dev/kvm", "/dev/dri/renderD128", "/dev/dri/renderD129"].map(String::from);
    let gaps = Devices::under(machine.root()).gaps(&EVERYTHING, &given, false);
    let [Gap::Broken { device: Device::Gpu, reason }] = &gaps[..] else { panic!("{gaps:?}") };
    assert!(reason.contains("renderD129"), "{reason}");
}

#[test]
fn a_description_that_names_a_missing_device_is_noticed_in_every_notation() {
    let machine = MachineFiles::new();
    machine.nvidia("620.85.02");
    for path in ["path: /dev/nvidia1", "path: \"/dev/nvidia1\"", "{\"path\":\"/dev/nvidia1\"}"] {
        let text = format!("nvidia.com/gpu\nx.so.620.85.02\n - {path}\n");
        machine.write("var/run/cdi/nvidia.yaml", &text);
        let gpu = Devices::under(machine.root()).gpu;
        assert!(gpu.broken[0].reason.contains("/dev/nvidia1"), "{gpu:?}");
        // There is nothing that could describe it anew.
        assert!(gpu.broken[0].fix.is_none());
    }
}

#[test]
fn doctor_only_asks_about_devices_that_a_box_wants() {
    let machine = MachineFiles::new();
    machine.device("dev/kvm", 0o666);
    machine.amd("dev/dri/card0", "dev/dri/renderD128");
    machine.write("sys/fs/selinux/booleans/container_use_dri_devices", "0 0");
    let devices = Devices::under(machine.root());
    let verdicts = |wanted: &[Device]| -> Vec<Verdict> {
        Device::ALL
            .iter()
            .flat_map(|it| devices.of(*it).findings(*it, wanted.contains(it)))
            .map(|it| it.verdict)
            .collect()
    };
    assert_eq!(verdicts(&[]), [Verdict::Good, Verdict::Hint]);
    assert_eq!(verdicts(&[Device::Gpu]), [Verdict::Good, Verdict::Warning]);
    let absent = Devices::under(MachineFiles::new().root());
    assert!(absent.kvm.findings(Device::Kvm, false).is_empty());
    assert_eq!(absent.kvm.findings(Device::Kvm, true)[0].verdict, Verdict::Warning);
}
