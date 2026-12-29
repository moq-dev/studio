Repository-specific review rules for `studio` (extends Quest's shared review rules, read from the base branch).

# Checks

- Does each change belong in the web client, headless mixer, UI-free `moq-scene` compositor, or `moq-egress`? Capture, codecs, audio, catalog, and transport belong upstream in `moq-dev/moq`.
- Can the mixer run without a display or web client? Can a script drive the same show operations as the web studio?
- Is this the cleanest long-term flag, API, web control, or scene-file shape (without pre-1.0 shims), and are `README.md` and `doc/` updated?
- Do measurements support claims about frame time, GPU copies, `queue.submit()` count, and encoder load?

# Not findings

- A missing compatibility shim or migration for something no release has shipped; Studio is unreleased.
