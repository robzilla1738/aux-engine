# Contributing to Aux Engine

Start with the [setup and render check](README.md#run-locally). The
[status page](docs/STATUS.md) describes implemented features and known gaps.
Use the [program state registry](docs/roadmap/README.md) (`docs/roadmap/packets.json`)
to find an area to work on and the [specification](SPEC.md) to check the
architectural constraints. The older [N00–N21 execution graph](docs/ROADMAP-EXECUTION-GRAPH.md)
remains the requirement index.

## Reproduce the problem

For a rendering bug, include a small self-contained HTML page, the command
you ran, and the expected and actual output. For JavaScript, reduce the
problem to an expression or a short script. Include your commit, OS and
architecture. Remove credentials and browsing data from examples and logs.
Follow the [security policy](SECURITY.md) for sensitive reports.

## Submit a change

1. Branch from the latest `main`. Keep each pull request focused on one
   observable behavior. Add a regression test near the affected code.
2. Cite the relevant standards section for a standards algorithm. Use
   independent implementations in clean-room components and keep browser
   shell dependencies out of the engine. See the [project rules](AGENTS.md).
3. Run the affected crate's tests, then [verify the workspace](README.md#verify-changes).
   Include the commands, results and any untested platforms in the pull request.
4. Explain what changed for users or embedders. Update the relevant docs
   and include [reproducible evidence](docs/EVIDENCE-BUNDLE.md) for changes
   to conformance claims. Keep downloaded corpora, local paths and raw
   machine logs out of commits.

Contributions are accepted under the MIT license. Identify the source and
license of any third-party data or fixtures and retain the required notices.
