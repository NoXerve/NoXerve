#!/bin/sh
# Words the docs no longer use, because the model they named is gone
# (docs/model.md): NoXerve is a WebAssembly library linked into every
# worker, nothing of it runs per node, and no program becomes a worker by
# embedding it. Code is left out until its crates are renamed with the move.
#
#     retired-terms.sh
set -eu
if git grep -niE 'runtime library|node-level|program worker' -- README.md 'docs/*.md' 'examples/*/README.md'; then
  echo "::error::retired terms: say NoXerve, the worker's own NoXerve, or a worker (docs/model.md)"
  exit 1
fi
