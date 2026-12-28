use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
};

use tempfile::TempDir;

pub struct MachineFiles(TempDir);

impl MachineFiles {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub fn root(&self) -> &Path {
        self.0.path()
    }

    pub fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn device(&self, path: &str, mode: u32) {
        self.write(path, "");
        fs::set_permissions(self.root().join(path), Permissions::from_mode(mode)).unwrap();
    }

    /// Its driver, loaded.
    pub fn nvidia(&self, version: &str) {
        self.write("sys/module/nvidia/version", &format!("{version}\n"));
        self.device("dev/nvidia0", 0o666);
        self.device("dev/nvidiactl", 0o666);
        self.card("dev/dri/renderD128", "0x10de");
    }

    pub fn toolkit_description(&self, driver: &str) {
        let text = format!(
            "kind: nvidia.com/gpu\ndevices:\n- name: all\n  containerEdits:\n    deviceNodes:\n    \
             - path: /dev/nvidia0\ncontainerEdits:\n  mounts:\n  \
             - hostPath: /usr/lib64/libnvidia-ml.so.{driver}\n"
        );
        self.write("var/run/cdi/nvidia.yaml", &text);
    }

    pub fn amd(&self, screen: &str, render: &str) {
        self.device(screen, 0o660);
        self.card(render, "0x1002");
    }

    fn card(&self, render: &str, vendor: &str) {
        self.device(render, 0o666);
        let name = render.rsplit('/').next().unwrap();
        self.write(&format!("sys/class/drm/{name}/device/vendor"), &format!("{vendor}\n"));
    }
}
