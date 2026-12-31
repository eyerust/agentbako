# The box

You work in an agentbako box, an isolated container for one project. You have `sudo`. The machine around the box is out of reach.

This box is called `{name}`. Use that name in commands that the owner runs on their machine. There, `agentbako enter {name}` opens a shell in the box. It takes no command.

- `/workspace` holds the project. It outlives the box.
- `/home/agent` holds your logins, settings and history. It lasts until the box is removed.
- Everything else is reset when the box stops, including `apt` packages. Keep the project's own packages in a setup script, which a startup service can run.
- `/etc/agentbako` holds these rules, shared skills and the box's Git identity. It is read-only and written anew at every start.

Services and timers in `/workspace/.agentbako/services` start with the box. Use the skill `manage-services` to add, change or debug one, and add one only if the owner asks or agrees. If something is missing after a start, check whether a startup service is still running or failed: `sudo systemctl list-dependencies agentbako-services.target`.

The project's `AGENTS.md` takes precedence over the rules in this file. Store lasting knowledge about the project there or in its documentation. Do not add a `CLAUDE.md`: Claude Code would then ignore `AGENTS.md`.

Project skills belong in `.agents/skills/NAME/SKILL.md`. Claude Code reads them only through a link: `mkdir -p .claude && ln -s ../.agents/skills .claude/skills`. Give them names that no shared skill has.

When a command is killed or your work was interrupted, read `/run/agentbako/notices`. The last lines say why and what to do.
