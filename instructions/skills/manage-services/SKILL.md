---
name: manage-services
description: Add, change, remove or debug services that start with the box, such as a project's setup, servers that stay up, and jobs on a timer. Use when something should run at every start, all the time or at set times, or when such a service fails.
---

# Manage services

The project keeps its services as normal systemd files in `/workspace/.agentbako/services`, in Git. The box starts them after every start. What you put into `/etc/systemd/system` instead is lost when the box stops.

Add one only when the owner asks or agrees. Suggest one if a step is needed after every start. Run a program that only the current task needs directly. Let a timer start agents only if the owner explicitly asks for that: they use up the subscription, and nobody watches them.

## Startup service

Prepares the box once per start:

```ini
# setup.service
[Unit]
Description=Install the project's packages

[Service]
Type=oneshot
RemainAfterExit=yes
User=agent
WorkingDirectory=/workspace
ExecStart=/usr/bin/just setup
```

It runs unattended and can be cut off, so the script must be able to run again and repair what is incomplete.

## Long-running service

Starts again after a crash:

```ini
# preview.service
[Unit]
Description=Preview of the website
# Only if it needs what setup installs
Requires=setup.service
After=setup.service

[Service]
User=agent
WorkingDirectory=/workspace
ExecStart=/usr/bin/python3 -m http.server 8080 --bind 127.0.0.1
Restart=always
RestartSec=5
```

## Job on a timer

Two files with the same name. The box starts only the timer:

```ini
# check-links.timer
[Unit]
Description=Check the links every week

[Timer]
OnCalendar=Sun 03:00 Europe/Berlin
Persistent=true
```

```ini
# check-links.service
[Unit]
Description=Check the links

[Service]
Type=oneshot
User=agent
WorkingDirectory=/workspace
ExecStart=/workspace/scripts/check-links
TimeoutStartSec=30min
```

- The box's clock is UTC, so name the owner's time zone.
- With `Persistent=true`, a job whose time passed while the box was down runs once after the next start. A job that was cut off is not repeated.
- If it needs setup, put `Requires` and `After` into the timer. Otherwise a stop during setup loses the run.
- Let it only read `/workspace` or work in its own clone, because agents may be working there.

## Rules

- Set `User=agent`. Without it, the service runs as root. Say why if it has to.
- Give programs with their full path. Services do not search the home: a script that needs tools from there adds `~/.local/bin` or `~/.cargo/bin` to `PATH` itself.
- Keep logins and keys out of the files.
- Choose a name that no package uses, such as `myproject-db` instead of `postgresql`. The box ignores names of installed services, names that contain `@` or begin with `agentbako-`, links, and timers without a service of the same name. `[Install]` sections have no effect.
- Tell the owner what the service does.

## Commands

| Task | Command |
|---|---|
| Add | `sudo systemctl daemon-reload && sudo systemctl start NAME` |
| Apply a change | `sudo systemctl daemon-reload && sudo systemctl restart NAME` |
| Remove | `sudo systemctl stop NAME`, delete the file, `sudo systemctl daemon-reload` |
| See all | `sudo systemctl list-dependencies agentbako-services.target` |
| See one | `sudo systemctl status NAME` and `sudo journalctl -u NAME` |
| See when jobs run | `sudo systemctl list-timers` |

For a job, start and restart its `.timer`, but look at the log of its `.service`. Stop and delete both to remove it. `start` on the `.service` runs the job at once, to test it.

Before you switch to a branch that lacks a service, stop it. Run `sudo systemctl daemon-reload` after the switch.

Check that a service does its work, not only that it is active.
