# rslaser plugin repository template

Copy this folder into a new repository to publish an rslaser plugin from your own GitHub
repository (the standard: `docs/dev/PLUGIN_STANDARD.md` of rslaser).

1. Rename `rslaser_example` / `rslaser-example` / the id `example` everywhere, and edit
   `rslaser_example/rslaser-plugin.toml` (summary, homepage, **permissions**).
2. Write the plugin in `rslaser_example/__init__.py` (`register(ctx)`, `PLUGIN_API = 2`).
3. Keep `version` equal in `pyproject.toml` and the manifest.
4. Tag a release: `git tag v0.1.0 && git push --tags`. The workflow
   `.github/workflows/release.yml` builds the wheel, checks it exactly as the plugin manager
   will (RECORD hashes, pure wheel, manifest), and attaches the wheel, `SHA256SUMS` and
   `rslaser-plugin-index.json` to the GitHub release.

Shops then install it in rslaser with **Options+ > Plugins > Repositories > Add**
`github:OWNER/REPO` (or `rslaser plugin repo add github:OWNER/REPO`), then Browse > Install, and
a service engineer enables it. Every later release is offered as an update.
