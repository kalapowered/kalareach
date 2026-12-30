# Contributing

## For maintainers

A run of a changed workflow proves nothing until somebody has read the change: read what a pull request
changes under `.github` and `scripts` before you approve its run.

The plugins are in [kalareach-plugins](https://github.com/kalapowered/kalareach-plugins). A given version of `kr`
uses one commit of that repository, and `scripts/plugins-sync.sh` updates to the latest version there that passes
its check. A change to both is first made there.

If you would like to try out the effects of such a modification here first, you can use
`scripts/plugins-local.sh` and pass it the path to your checkout of kalareach-plugins. Afterwards, cargo
commands here will build and test all code with the plugins found in that directory, until you invoke the
script without an argument again. This will modify `.cargo/config.toml` and the lock files. Those changes
should not be committed.
