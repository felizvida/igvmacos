# Switchability Implementation Backlog

Concrete implementation backlog for turning the current prototype into a switchable replacement for one serious IGV workflow.

This document sits between:

- the high-level strategy in [researcher-workflow-roadmap.md](/Users/liux17/codex/igv/docs/researcher-workflow-roadmap.md)
- the parity gap inventory in [igv-parity-backlog.md](/Users/liux17/codex/igv/docs/igv-parity-backlog.md)

The planning rule here is simple:

- do not optimize for more shell polish until the evidence viewport is trustworthy
- optimize for one switchable workflow before broad feature breadth

## First switchable workflow

The first workflow to optimize for is:

- tumor/normal short-read DNA review
- custom local genome
- `BAM/CRAM + index`
- `VCF.gz + index`
- annotation track
- one quantitative track such as `bigWig` or `SEG`
- optional remote URLs with explicit indexes and headers
- sample metadata and cohort presets
- seeded review queue with note/status export

The switchability question is:

- can a heavy IGV user finish a 20-50 locus review sitting without reopening classic IGV to double-check the evidence?

## Repo ownership model

The implementation should stay organized around four code ownership lanes.

### 1. Rust data plane

Primary files:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- future Rust modules under `src/`

Owns:

- indexed local and remote file access
- reference/genome services
- BAM/CRAM/SAM summarization and tiles
- VCF parsing and locus summaries
- quantitative track summaries
- CLI and automation primitives

### 2. Native review shell

Primary files:

- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/MainWindow.h](/Users/liux17/codex/igv/desktop/MainWindow.h)
- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [desktop/GenomeCanvas.h](/Users/liux17/codex/igv/desktop/GenomeCanvas.h)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)
- [desktop/RustBridge.h](/Users/liux17/codex/igv/desktop/RustBridge.h)

Owns:

- track controls and view state
- locus review interaction
- track rendering and layout
- review queue integration with real evidence
- export flows and user-visible trust messaging

### 3. Session and schema layer

Primary files:

- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)
- [desktop/SessionParsers.h](/Users/liux17/codex/igv/desktop/SessionParsers.h)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)

Owns:

- native session schema evolution
- IGV XML import mapping
- case manifest schema
- remote URL, index, and header persistence
- readiness checks and switchability diagnostics

### 4. Verification and CI

Primary files:

- [tests/session_parsers_test.cpp](/Users/liux17/codex/igv/tests/session_parsers_test.cpp)
- [CMakeLists.txt](/Users/liux17/codex/igv/CMakeLists.txt)
- [.github/workflows/ci.yml](/Users/liux17/codex/igv/.github/workflows/ci.yml)

Owns:

- parser and schema tests
- Rust unit tests
- build/test coverage in CI
- fixture-driven regression protection
- switch workflow smoke gates

## Milestone plan

## Milestone 1: Data Trust Backbone

Goal:
make local and remote genomic assets load predictably enough that every later renderer can rely on one trusted substrate.

### Epic M1.1: Indexed asset transport

Outcome:
the app can open local and remote assets with explicit index paths and reliable readiness diagnostics.

Primary repo areas:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/RustBridge.h](/Users/liux17/codex/igv/desktop/RustBridge.h)

Implementation slices:

- add a Rust IO abstraction for local files and remote byte-range sources
- persist explicit `source`, `index_source`, and optional request-header metadata in sessions/manifests
- surface remote/index/auth failures through readiness and viewport messaging
- keep the UI honest when a track is configured but not fully loadable

Test gates:

- extend [tests/session_parsers_test.cpp](/Users/liux17/codex/igv/tests/session_parsers_test.cpp) with manifest/session round-trip coverage for remote URL, explicit index, and header fields
- add Rust unit tests in [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs) for local vs remote source validation
- CI must pass `cargo test`, `cmake --build`, and `ctest`

### Epic M1.2: Genome and reference service

Outcome:
custom local genomes and reference sequence retrieval become first-class instead of a fixed menu.

Primary repo areas:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)

Implementation slices:

- define a genome asset model for FASTA, 2bit, `.genome`, and derived reference metadata
- add session-safe genome switching and rebinding rules
- make the viewport able to request reference bases for a locus
- show explicit genome mismatch and unloaded-reference status in the UI

Test gates:

- parser tests for custom genome persistence and mismatch diagnostics in [tests/session_parsers_test.cpp](/Users/liux17/codex/igv/tests/session_parsers_test.cpp)
- Rust tests for genome identifier normalization and locus/reference requests

### Epic M1.3: Real annotation baseline

Outcome:
annotation tracks stop being decorative and become a trustworthy part of locus context.

Primary repo areas:

- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)

Implementation slices:

- introduce data-backed gene/exon model summaries from annotation files
- render annotation intervals, labels, and locus overlap honestly
- persist annotation-specific display state in sessions

Test gates:

- Rust unit tests for annotation interval selection
- parser tests for annotation track session persistence

### Milestone 1 exit criteria

- one manifest can describe local and remote assets, explicit indexes, and custom genome state
- reference and annotation tracks render from real data
- readiness panel and viewport messaging explain missing index, genome mismatch, and remote load failure clearly
- reopening the same manifest reproduces the same sources and genome binding

## Milestone 2: Alignment Review Beta

Goal:
make the app trustworthy for read-level evidence at candidate loci.

### Epic M2.1: BAM/CRAM alignment engine

Outcome:
indexed `BAM` and `CRAM` become first-class, not placeholders or `SAM`-only previews.

Primary repo areas:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/RustBridge.h](/Users/liux17/codex/igv/desktop/RustBridge.h)
- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)

Implementation slices:

- replace ad hoc alignment preview functions with a reusable BAM/CRAM summary API
- support visibility-window gating backed by real indexed reads
- compute coverage lane, read pileup lane, and optional RNA junction lane from real data
- keep unsupported states explicit when an asset cannot yet be interpreted

Test gates:

- Rust unit tests for locus-bounded read selection, coverage summarization, and junction extraction
- add fixture-based smoke coverage for one small indexed BAM and one CRAM asset

### Epic M2.2: Read-level trust interactions

Outcome:
the locus view feels inspectable, not just drawable.

Primary repo areas:

- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)

Implementation slices:

- add per-track controls for track height, display mode, and visibility window
- expose sort/group controls for alignment lanes
- surface loaded-read counts, partial-load status, and reason-for-missing-data messaging
- add click/hover detail affordances for reads and coverage summaries

Test gates:

- session round-trip coverage for alignment display settings in [tests/session_parsers_test.cpp](/Users/liux17/codex/igv/tests/session_parsers_test.cpp)
- local GUI smoke checklist for track height, sort/group, and locus change persistence

### Epic M2.3: Session fidelity for reviewed loci

Outcome:
alignment review state survives reopen without drift.

Primary repo areas:

- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)

Implementation slices:

- persist track order, visibility, height, alignment display mode, and active locus cleanly
- preserve review queue, notes, and current genome binding across reopen
- make import/export loss obvious when an IGV XML session cannot preserve a native-only control

Test gates:

- session parser tests for full alignment track state persistence
- reopen smoke path: open -> review -> save -> reopen -> compare visible state

### Milestone 2 exit criteria

- a prepared 20-locus tumor/normal case can be reviewed using only the native app for alignment evidence
- local and remote indexed BAM/CRAM sources both load within visibility windows
- track controls persist across save/reopen
- a heavy user would not need classic IGV for basic pileup confirmation

## Milestone 3: Variant + Quantitative Switch Workflow

Goal:
complete the first switchable somatic review loop by joining real alignments to real variant and quantitative context.

### Epic M3.1: VCF review surface

Outcome:
variant inspection becomes a real review surface instead of file presence.

Primary repo areas:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)

Implementation slices:

- add locus-bounded variant extraction from indexed VCF
- render genotype/sample rows with tumor vs normal comparison
- support sorting/grouping by genotype, sample name, depth, and quality
- connect sample metadata and cohort presets to the variant surface

Test gates:

- Rust tests for locus-bounded VCF summaries
- parser/session tests for variant-specific display state
- fixture-driven acceptance coverage for one multi-sample VCF

### Epic M3.2: Quantitative comparison tracks

Outcome:
one quantitative track can participate in the same switch workflow with real controls.

Primary repo areas:

- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionTypes.h](/Users/liux17/codex/igv/desktop/SessionTypes.h)

Implementation slices:

- add data-backed `bigWig`, `bedGraph`, or `SEG` summaries
- ship at least line/bar/heatmap modes for one core quantitative path
- add autoscale and group autoscale
- persist quantitative display settings in sessions

Test gates:

- Rust tests for quantitative window summaries
- session tests for autoscale and display-mode persistence

### Epic M3.3: Review queue tied to real evidence

Outcome:
the current review shell becomes a true evidence workflow rather than a wrapper around preview tracks.

Primary repo areas:

- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/GenomeCanvas.cpp](/Users/liux17/codex/igv/desktop/GenomeCanvas.cpp)
- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)

Implementation slices:

- show review queue context directly against loaded alignment/variant/quantitative evidence
- ensure report export captures track state that corresponds to the reviewed locus
- preserve preset, sorting, and locus state in exported artifacts

Test gates:

- parser/export tests in [tests/session_parsers_test.cpp](/Users/liux17/codex/igv/tests/session_parsers_test.cpp)
- smoke path for review queue -> note -> export -> reopen

### Milestone 3 exit criteria

- a user can review `BAM/CRAM + VCF + annotation + one quantitative track` in one case
- sample metadata and cohort presets affect both variant and review workflows
- queue, notes, and exports are tied to real evidence and reopen deterministically
- the app is credible for one real somatic-review job without classic IGV open beside it

## Milestone 4: Pilot Hardening and Automation

Goal:
make the first switchable workflow reproducible for teams and pipelines.

### Epic M4.1: CLI and batch entry points

Primary repo areas:

- [desktop/main.cpp](/Users/liux17/codex/igv/desktop/main.cpp)
- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)
- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)

Implementation slices:

- launch with manifest, genome, locus, and track arguments
- add batch-style report/export templates for prepared cases
- preserve parity with the native review queue and export model

Test gates:

- command-line smoke coverage in CI for open-and-export flows

### Epic M4.2: Pilot-quality reopenable evidence bundles

Primary repo areas:

- [desktop/MainWindow.cpp](/Users/liux17/codex/igv/desktop/MainWindow.cpp)
- [desktop/SessionParsers.cpp](/Users/liux17/codex/igv/desktop/SessionParsers.cpp)
- [src/lib.rs](/Users/liux17/codex/igv/src/lib.rs)

Implementation slices:

- bundle session state, notes, queue, and snapshots into a stable artifact
- support deterministic reopen of exported review artifacts
- add clearer provenance inside reports and bundles

Test gates:

- export/import regression tests
- CI coverage for artifact creation and reopen

### Milestone 4 exit criteria

- the same prepared case can be opened and exported from both GUI and CLI
- exported review artifacts can be reopened with the same queue and display state
- pilot users can run the switch workflow repeatedly without manual setup drift

## Backlog discipline

Until Milestone 3 is complete, defer these unless they directly unblock the switch workflow:

- hosted track catalogs
- BLAT integration
- broad preference parity
- advanced ROI actions
- arithmetic/combined track operations
- general cloud polish beyond what the first workflow needs

## Definition of done for switchability

The switchability program is complete for the first workflow only when all of the following are true:

- a heavy IGV user can review a real tumor/normal case in this app without reopening classic IGV for confirmation
- local and remote indexed assets both behave reliably
- custom genome, track state, review state, and exports reopen deterministically
- the viewer is honest about missing or partial data rather than drawing plausible placeholders
- CI and fixture tests protect the first workflow against regressions
