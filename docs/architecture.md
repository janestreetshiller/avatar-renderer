# Avatar Renderer — architecture

## Outcome

The renderer produces a canonical smooth performance and an optional tactile
comparison from one isolated character package and one audio clock:

1. `smooth`: continuous facial controls, coarticulation, corrective shapes,
   and restrained secondary motion.
2. `papier_mache`: deliberately tactile materials and held-pose motion.

The procedural master rig is smooth-capable. Papier-mache behavior is a
profile applied to that rig, not a replacement-head character. The registered
atlas backend drives localized mouth and eyelid regions from the registered
atlas, projected as an unpacked RGBA sequence onto a 2.5D portrait card.

The Rust rewrite adds the third consumer the reference design anticipated:
the real-time GPU renderer window, which samples the same deterministic
engine from absolute presentation time and renders the rig contract directly.

## Data flow

```
Immutable local audio
        |
        v
Deterministic control timeline (one per narration)
        |
        v
AnimationEngine (avatar-core)  <---  CharacterPackage (isolated metadata)
        |
        +--> backend-neutral per-frame controls
        |        |
        |        +--> avatar-viewer: live GPU head at the presentation rate
        |        +--> avatar-cli controls: exported control document
        |        +--> Blender render job: offline proof frames
        |
        +--> Registered atlas backend (avatar-pipeline sequence)
                 |
                 +--> deterministic RGBA PNG sequence + hash-bound manifest
                        |
                        +--> proof packaging/validation (ffmpeg evidence)
```

## Determinism rules

- Every random value derives from blake2b over `"<seed>|<channel>|<index>"`
  with fixed personalization; no global RNG state exists.
- Sampling is absolute-time: `sample(t, i)` is identical regardless of frame
  rate, chunk size, call order, or skipped frames.
- Integrity hashes use one canonical JSON encoding (compact, recursively
  sorted keys) everywhere, so a hash proves exactly one semantic payload
  regardless of source formatting.
- The offline sequence writes atomic PNG files and a manifest binding the
  input bytes and the ordered frame sequence.

## Character isolation

`characters/<character-id>/` is the unit of character ownership. A validated
package contains public registration, rig, animation, and opaque asset
metadata; original pixels and audio remain outside the checkout. Character
asset IDs are namespace-bound to their owner, and the loader rejects
cross-character references, path traversal, symlinks, committed source
hashes, and private paths.

Shared engine code and render backends live outside character packages. A
shared backend may consume any validated package, but character-specific
coordinates, limits, voice references, and outputs never silently fall back
to another character's data.

## Stable interfaces

### Control timeline

`{"schema_version": 1, "audio_sha256": "...", "duration": seconds,
"seed": n, "animation_hz": hz, "blink_times": [t...],
"events": [{"time": t, "viseme": name, "intensity": x, "jaw_open": y}, ...],
"control_timeline_sha256": "..."}`

The semantic hash is computed over the document without its own hash field,
using the canonical JSON encoding.

### Facial controls

The long-term rig consumes continuous normalized controls:

- jaw open and forward;
- mouth close, press, funnel, pucker, and wide;
- upper-lip raise and lower-lip depress;
- P/B/M closure and F/V contact;
- tongue/TH indication;
- rounded and open vowel families;
- left and right blinks, eyelids, and brows;
- cheek raise, gaze, head, and neck pose;
- a restrained explicit intent layer.

Blend no more than two adjacent viseme families. Preserve full P/B/M closure.
Prosody may influence emphasis and blink opportunity, but it must not be
treated as a reliable semantic-emotion classifier.

### Eye performance

The eye engine is evaluated from absolute audio-clock time. Its seeded
procedural layer provides fixations, drift, micro-saccades, asymmetric
blinks, and lid follow; explicit fixation, prosody, and semantic cues can
override or bias specific windows. Semantic tags are metadata only: they
never map to emotion, and two tags with identical numeric directives produce
identical controls.

### Render job

`schemas/render-job.schema.json` is the process boundary for offline Blender
renders. Job documents are machine-local and ignored by Git. Paths outside
`/private-inputs` and `/render-output` are invalid for job media, and the
runtime additionally verifies that resolved paths do not traverse a symlink
outside the approved roots.

## Privacy contract

Every source asset is mounted read-only by the machine-local asset registry
(see `docs/local-assets.md`). `avatar guard` refuses raw media extensions,
tracked local/private/output roots, and unbound `.blend` binaries, and binds
every asset by SHA-256. A renderer must fail closed if a declared hash,
control-timeline hash, frame count, or audio clock does not match.

## Visual acceptance

Validate technical integrity first, then inspect each final render at normal
and half speed before making a visual acceptance claim. The automated
back-tests prove cadence, smoothness, binding, and absence of black frames;
they do not replace human review.
