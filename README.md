# agentbako

Isolated boxes for coding agents, on your own Linux machine.

Each box holds one project and runs Claude Code, Codex and Antigravity. You work with them through their own apps and remote control. Inside a box, agents have `sudo` and need no permission prompts, because the box is the security boundary.

> [!NOTE]
> agentbako is in early development and has only been tested on Fedora Atomic (Bazzite). Other systems that meet the [requirements](#requirements) may work.

## Highlights

- **One project per box.** Agents reach their project and their own home, not your files or other boxes.
- **Clean after every stop.** Only `/workspace` and `/home/agent` persist. Everything else is reset.
- **Services that come back.** A project can bring its own setup, servers and timers, which start with the box.
- **Reviews and previews in your browser.** Private links lead to code reviews and web prototypes inside a box.
- **Shared rules and skills.** Every agent starts with the same instructions.
- **Protection for the machine.** Boxes give way before memory or disk space runs out.
- **Optional devices.** A box can use KVM and graphics cards.

## Requirements

- Linux on x86-64 with cgroup v2
- systemd, including user services that keep running without a login
- Rootless Podman with Quadlet, storing its images on the same disk as your home
- Git and `curl`
- 65,536 subordinate user and group IDs per box in `/etc/subuid` and `/etc/subgid`, after a first 65,536 that stay with your other containers

SELinux is recommended. It adds a second barrier between boxes. Without it, only user IDs and namespaces separate them.

## Installation

```
curl -fsSL https://github.com/eyerust/agentbako/releases/latest/download/install.sh | sh
```

The script puts one file into `~/.local/bin` and runs `agentbako doctor`, which checks your machine and offers to fix what is wrong. To install newer versions, run `agentbako update`.

## Quick start

```
agentbako create my-project  # asks for profile, workflow, Git identity and devices
agentbako login my-project   # logs in to the agents and turns on remote control
```

Continue in the agents' apps. When you have accepted their work:

```
agentbako sign my-project    # signs the commits with your key
agentbako publish my-project # pushes them to GitHub
```

## Commands

| Command | Purpose |
|---|---|
| `create BOX` | Create a box and start it |
| `login BOX` | Log in to agents and turn on their remote control |
| `enter BOX` | Open a shell in a box |
| `start BOX`, `stop BOX` | Start or stop a box |
| `restart BOX` | Apply new settings or a new image. Interrupts the box's agents |
| `remove BOX` | Remove a box and its home. Keeps its workspace |
| `list` | Show boxes and kept workspaces |
| `sign BOX` | Sign the commits you accepted |
| `publish BOX` | Push signed commits to GitHub |
| `check-instructions BOX` | Ask each agent whether it sees all rules and skills |
| `collect` | Copy conversations to the box that learns from them |
| `config` | Change the settings |
| `doctor` | Check the machine and offer repairs |
| `update` | Install the newest agentbako, then build an image with the newest agents |

`agentbako help COMMAND` shows all options.

## Configuration

### Boxes

These choices are made when a box is created and last until it is removed. Updates to a profile, a workflow or a Git identity arrive at the next start.

| Option | Values |
|---|---|
| `--profile` | The programs in the box. `base` has the agents, Node, `just`, difit and a browser. `gtk` adds Rust, GTK 4, libadwaita, Flatpak and Broadway |
| `--workflow` | How agents work: `software` or `none` |
| `--git` | A Git configuration file on your machine, or `none`. Only its name, its address and the public half of an SSH signing key enter the box |
| `--kvm` | Lets the box run virtual machines. `--kvm=no` skips the question |
| `--gpu` | Lets the box use your graphics cards. `--gpu=no` skips the question |

### Settings

`agentbako config` opens `~/.config/agentbako/config.toml` in `$VISUAL`, `$EDITOR` or nano, and creates it if needed. In the editor, it also shows settings that your file lacks, commented out. Only valid settings are saved. The defaults are:

```toml
auto_update = true        # the weekly image, and the look for a new agentbako
max_memory_used = "90%"   # of the whole machine. Boxes give way first
min_disk_free = "50GB"    # below this, all boxes are stopped until there is space

[box]                     # from the next start of a box
cpus = 4
processes = 4096

[links]
# host = "…"              # see Links. Off by default

[feedback]
# to = "…"                # see Feedback. Off by default
# from = ["…"]
```

With `auto_update`, a new image is built every week. A box uses it from its next start.

### Agent instructions

At every start, a box receives facts about itself, notes about its programs, and the workflow, as one file of rules and a set of skills. They are read-only.

A project's own `AGENTS.md` takes precedence. A project can add skills under new names in `.agents/skills`. Claude Code finds them only through a link from `.claude/skills`.

## Links

Each box can show two web pages: a review in difit, and a preview of a web prototype or GTK app. Agents post the links in the chat. `agentbako list` shows them too, and `agentbako list --links` prints the full addresses. They open on any device in your private network, such as Tailscale or WireGuard.

### Setup

Links are off by default. To turn them on, set the name under which your other devices know this machine, then restart your boxes:

```toml
[links]
host = "bazzite.example.ts.net"
```

Use the full name in the private network, since a short one may also lead to your home network. `agentbako doctor` shows the addresses.

If links open on this machine but not on others, allow TCP ports 28100 to 28199 in your firewall, only for your private network. With firewalld and Tailscale:

```
sudo firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="100.64.0.0/10" port port="28100-28199" protocol="tcp" accept'
sudo firewall-cmd --reload
```

### Security

> [!WARNING]
> Treat a link like a password. Whoever has it and can reach your machine can run commands in that box.

Each link holds a key that lasts until the box is removed, and the browser remembers it. Other boxes and devices cannot get in without it.

- Connections use plain HTTP. Your private network has to encrypt them, as Tailscale and WireGuard do.
- The agent controls what a page shows. Never type a password into one.
- To a browser, everything under this machine's name is one site. Scripts of box pages can read cookies that other services on this machine left open to scripts, and can set some of their own.

### Limitations

- A link always shows what runs in the box now, so an older link leads to the newest review.
- Cookies do not pass between the browser and the box, so a prototype cannot use them to keep you logged in.
- Only the start page can be opened directly. Bookmarks of pages deeper inside do not work.
- If links or other services on this machine suddenly refuse you, clear the browser's cookies for its name and open the link again.

## Signing and publishing

### Signing

`agentbako sign` copies the box's current branch to your machine, shows every change and signs the commits with the key from the box's Git configuration file. The key never enters the box.

It covers all commits that no remote has yet, and gives them new IDs. It relies on the box only for which commits those are, so it names the commit below them.

### Publishing

`agentbako publish` pushes the box's current branch from your machine, with your own Git login. Boxes have no GitHub login. The first time, it asks for the address of an empty GitHub repository. `owner/name` uses SSH, and `https://github.com/owner/name` uses your credential helper. `--to` changes the address later.

- Only commits that you signed are published, and they are shown first. If a commit by somebody else is already in another branch on GitHub, `publish` says so, links to it and asks.
- Nothing on GitHub is ever overwritten. If GitHub has commits that the box lacks, `publish` puts them into the box and stops, so that the agent can build on them.
- `--tag v0.1.0` also publishes a signed tag, from which GitHub can build a release.

### Search for private information

`sign` and `publish` search commits for links to boxes, your user name and home folder, names of your machine and private network, and common formats of keys and logins. The search catches carelessness, not everything, so review the changes yourself, too. It leaves out:

- names that your commits or your GitHub address show anyway, and a machine that is only called after its system, such as `bazzite`
- the name of your private network, if links are off
- commits that are already on GitHub, in any branch

## Feedback

One box can learn from the work in others, for example to improve its rules and skills. There is one read-only copy, in the box you choose. Each `agentbako collect` replaces it entirely with the conversations that the boxes you named have at that moment, with known keys masked. If that fails, the old copy stays.

```toml
[feedback]
to = "agentbako"
from = ["my-app", "site"]
```

Restart the box in `to` once, then run `agentbako collect` and ask an agent there to look at the conversations. They hold everything from Claude Code, Codex and Antigravity: what you and the agents wrote, and what their tools did and saw.

- Nothing is copied until you run `agentbako collect`. Boxes in `from` may be stopped.
- There is no history. What an agent deleted in its box is also gone from the next copy. Claude Code deletes conversations after about 30 days.
- To end it, empty `from` and collect once more.

> [!WARNING]
> Masking knows common formats of keys and logins, not every one. The agent that reads the copy sends parts of it to its provider. It also reads text from strangers, such as web pages, so check what it proposes.

## Devices

A box gets no devices unless you choose them when you create it.

- **KVM** exposes more of your machine's kernel to the box. A flaw there could let a box take over the machine. Such flaws are rare.
- **Graphics cards** expose the driver, which is larger and has flaws more often. Boxes also share the card with your screen: nothing limits graphics memory, and a box can make the screen hang.

NVIDIA cards need `nvidia-container-toolkit` 1.18 or newer, which Bazzite's NVIDIA images contain. AMD and Intel cards should work but are untested. `agentbako doctor` shows what boxes can use.

If a card stops working, for example after a driver update, `start` and `restart` start the box without it and say why. After the repair, run `agentbako restart`.

## Resource protection

Your own programs come first. Boxes share the memory that those leave below `max_memory_used`. A service watches this, and the disk:

- **Boxes use more memory than is left for them:** the largest process in the largest box is killed. The box goes on. If most of its memory is in files, such as in `/run`, the box is restarted.
- **`max_memory_used` is reached, and your programs leave almost nothing of it for boxes:** after 10 seconds, all boxes are stopped. "Almost no" means less than 2 GB, or less than a tenth of the memory on machines with less than 20 GB.
- **The disk is nearly full**, with less than `min_disk_free`: all boxes are killed at once. Their files are kept.

Boxes that were stopped for one of these reasons start again by themselves, one after the other, once there is room: that much memory below `max_memory_used`, and 2 GB more than `min_disk_free`. A start by hand needs the same. Work that was interrupted does not go on by itself. If something else regularly needs much memory, such as a backup at night, a higher `max_memory_used` keeps boxes running.

You get a notification, and `agentbako list` shows the reason and which boxes wait. Agents find it in `/run/agentbako/notices`.

## Development

```
just setup      # install what the VM tests need. For Ubuntu, as in a box
just check      # formatting, lints and fast tests
just test-vm    # test real boxes in a Fedora VM
just build      # build one file that runs on any x86-64 Linux
```

To try a build, copy `target/x86_64-unknown-linux-musl/release/agentbako` to `~/.local/bin` and run `agentbako doctor`. Such a build calls itself `dev`, and `agentbako update` offers to go back to the release.

## License

[MIT](LICENSE)
