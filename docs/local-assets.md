# Private asset handling

## Non-negotiable boundary

The supplied narration, expression atlas, and phone reference are private local
inputs. Do not commit them, add them to Git LFS, pack them into a `.blend`, bake
them into a container image, attach them to an issue, place them in a GitHub
Actions artifact, or send them to an external rendering or generative service.

Repository storage is not a privacy mechanism. The two small authored `.blend`
files are tracked directly only because each is hash-bound to a sidecar that
declares zero packed private image, sound, or movie datablocks.

## Isolated local layout

Set `AVATAR_ASSET_ROOT` to a directory outside the repository and give each
source an opaque, unique asset ID:

```text
$AVATAR_ASSET_ROOT/
  asset-manifest.json
  originals/
    audio/<audio-id>/original.mp3
    identity/<identity-id>/original.png
    scene/<scene-id>/original.jpeg
  controls/<timeline-id>/controls.json
  derived/<job-id>/
  jobs/<job-id>.json
  audit/<job-id>/
```

Each `original.*` is the byte-for-byte user-supplied file. Store only one source
per leaf directory. Never reuse a leaf for another revision and never modify a
source in place. Corrections or registrations become a new derived asset with a
new ID and hash while the original remains intact.

Keep the three original source directories independent. The expression atlas is
not an audio attachment, the phone scene is not an identity texture, and neither
should be flattened into a combined convenience image. Derived crops, meshes,
textures, analysis audio, and timelines belong under their own job or derived ID.

`asset-manifest.json` is also local and untracked. It is the input to the deep
asset guard and uses absolute paths so containment can be proven independently of
the current working directory:

```json
{
  "schema_version": 1,
  "assets": [
    {
      "id": "voice_fixture",
      "role": "audio_clock",
      "path": "/absolute/private/root/originals/audio/voice_fixture/original.mp3",
      "sha256": "64-lowercase-hex-characters"
    },
    {
      "id": "character_reference",
      "role": "expression_reference",
      "path": "/absolute/private/root/originals/identity/character_reference/original.png",
      "sha256": "64-lowercase-hex-characters"
    },
    {
      "id": "phone_reference",
      "role": "scene_reference",
      "path": "/absolute/private/root/originals/scene/phone_reference/original.jpeg",
      "sha256": "64-lowercase-hex-characters"
    }
  ]
}
```

Replace each placeholder hash locally; never commit this manifest. Run:

```bash
cargo run -p avatar-cli -- guard \
  --repo /absolute/path/to/avatar-renderer \
  --asset-manifest "$AVATAR_ASSET_ROOT/asset-manifest.json"
```

## Registration record

A local job records every private input with:

- opaque `asset_id`;
- semantic `role`;
- lowercase SHA-256 of the exact file;
- read-only `/private-inputs/originals/...` mount path; and
- `immutable: true`.

For a character expression reference, the job's `asset_id` is the character-
scoped opaque ID declared by `characters/<character-id>/character.json`, such as
`charasset:example:asset_01`. The machine-local inventory may retain its own stable
storage ID; the private job is the explicit, hash-checked binding between that
local record and the character-owned runtime role. Do not commit that binding.

Record the control timeline separately, including both its own SHA-256 and the
hash of the audio clock from which it was derived. Do not store original filenames
or personal metadata in committed configuration.

Before each render:

1. Resolve the path and reject symlinks escaping the asset root.
2. Recompute the file hash and compare it to the local job.
3. Mount the original tree read-only.
4. Decode analysis media into job-scoped disposable storage.
5. Write frames and output only under the job's isolated render directory.
6. Bind the render manifest to character package, source, scene, style, timeline,
   and output hashes.

## Blender rules

- Never use **File > External Data > Pack Resources** on a supplied source.
- Inspect tracked scenes for packed images, sounds, movie clips, fonts, and cache
  blobs before commit.
- A tracked `.blend` may contain the authored rig and procedural materials. It
  must not contain the supplied source bytes or an embedded render result.
- Use private references only while authoring, then remove the reference datablock
  and purge orphans before saving an approved scene.
- Store lossless frame sequences outside the checkout. Do not save renders into a
  Blender scene or video-sequence-editor strip that becomes packed data.
- Treat a sculpted identity mesh as private project IP even though it is a
  derived work; it belongs only in this private repository.

## Local worker provisioning

The manual render workflow assumes these worker-local roots already exist:

```text
/srv/avatar-project/private/   # asset-manifest.json plus read-only originals/
/srv/avatar-project/jobs/      # ignored local job documents
/srv/avatar-project/renders/   # writable persistent output
```

Provision those directories outside GitHub Actions. Do not encode source media
as a repository secret, workflow input, base64 environment variable, cache, or
artifact. Secrets are for credentials, not bulk private assets.

The rendering container uses `--network none`, a read-only root filesystem,
read-only repository and input mounts, and a separate writable output mount. Its
logs must use opaque IDs and must not print original filenames, transcripts,
EXIF, full hashes, or private paths.

## Backups and recovery

Keep an encrypted backup of `originals/` separate from transient frames and
caches. Validate backup hashes periodically. Deleting `derived/` or `renders/`
must never delete or mutate `originals/`. Prefer recoverable moves to a dedicated
quarantine or trash location when cleaning material outputs.

## Adding a new asset

1. Create a new opaque ID and isolated leaf directory.
2. Copy the source once without conversion or metadata rewriting.
3. Compute and record its SHA-256 in a local inventory and job.
4. Mark the original read-only at the filesystem level where practical.
5. Run the repository asset guard before committing any related code.
6. Confirm `git status --ignored` shows the media ignored and `git ls-files`
   contains no source or rendered media.

If a source must ever leave the local machine, stop and obtain separate explicit
authorization that identifies the exact asset, recipient, storage, retention,
and deletion policy.
