---
title: Getting started
description: Install sklad, create a knowledge base with one kind of note, search it, and connect Claude Code to it.
---

In this tutorial you create a knowledge base with one kind of note, write a note, search it from the command line, and then serve it to Claude Code over MCP.

You need Nix with flakes enabled, git, and (for the last part) Claude Code.

## 1. Install sklad

```sh
nix profile install github:Zebradil/sklad
sklad --version
```

## 2. Create the knowledge base

Make a working directory and initialize a knowledge base inside it. `sklad init` creates a git repository and a `.gitignore` for the sidecar files sklad writes while saving:

```sh
mkdir sklad-tutorial && cd sklad-tutorial
sklad init --path kb
cd kb
```

## 3. Define a kind of note

sklad learns what your notes look like from `.kb/framework.toml`. Create it with one kind, `note`, stored as `notes/<slug>.md` with a required `created` date:

```sh
mkdir -p .kb/templates
cat > .kb/framework.toml <<'EOF'
version = 1

[kinds.note]
label = "Notes"
description = "Anything worth keeping."
file = "notes/{slug}.md"
template = "note"

[kinds.note.fields]
tags    = { type = "tags" }
created = { type = "date", required = true }
EOF
```

Then give the kind a template. `sklad new` fills in `{{date}}` and `{{title}}`:

```sh
cat > .kb/templates/note.md <<'EOF'
---
created: {{date}}
tags: []
---

# {{title}}
EOF
```

## 4. Write and find a note

Create a note from the template, add a sentence, and search for it:

```sh
sklad new note "Backup plan"
echo "Nightly restic snapshots of the home directory, kept for 30 days." >> notes/backup-plan.md
sklad search restic
```

`sklad new` prints the path it wrote, `notes/backup-plan.md`, and the search finds the new section:

```text
notes/backup-plan.md:6-7  Backup plan  Nightly restic snapshots of the home directory, kept for 30 days
```

Check the knowledge base against its definition, then commit:

```sh
sklad check
git add -A && git commit -m "Add first note"
```

`sklad check` prints nothing and exits with status 0 when every file is valid.

## 5. Serve it to Claude Code

Go back to the working directory, create a bearer token, and start the server:

```sh
cd ..
SKLAD_KB_PATH=kb sklad token create --name laptop --scopes kb:read,kb:write
SKLAD_KB_PATH=kb sklad serve
```

The token is printed once, as `kbsk_…`; copy it. The token database is created at `state/auth.sqlite` under the working directory, and the server listens on `http://127.0.0.1:8080`.

In another terminal, register the server with Claude Code, replacing the token:

```sh
claude mcp add --transport http sklad http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer kbsk_…"
```

Start Claude Code and ask it to search your knowledge base for "restic". It answers through the `kb_search` tool, from the note you wrote.

:::caution[Unverified]
The Claude Code conversation was not run while writing this page. The server's MCP handshake was verified with curl, and `claude mcp add` was verified to register the server.
:::

## Next steps

- [The framework definition](../concepts/framework-definition/) explains everything `.kb/framework.toml` can describe: directory units, states, required sections, and tasks.
- The [CLI reference](../reference/cli/sklad/) lists every command and flag.
