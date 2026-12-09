# Recording the demo GIFs

Most demo GIFs are recorded inside Docker/Podman builds with
[evp](https://github.com/HalFrgrd/evp), driven by the tapes in `tapes/` and the
Dockerfiles in `docker/demo_*.Dockerfile`. That pipeline is hermetic and works
in CI (see `.github/workflows/generate-demos.yml`).

## The AI prediction section is different

The "hikou uses AI to predict your next edit" section of
`demo_overview.tape` shows live Cursor Tab predictions. Recording it needs two
things the hermetic build pipeline does not have:

1. **Network access** to `api2.cursor.sh` during recording.
2. **Cursor credentials** — a valid `CURSOR_ACCESS_TOKEN`.

Without them the prediction simply never arrives, and the `Tab` in the tape
falls back to ordinary completion, which looks wrong in the GIF.

### Recording locally with your own login

The token must never end up in an image layer or in the repository. Record at
container *run time* (not build time), passing the token as an environment
variable:

```bash
# 1. Build the base demo image (as usual, see docker-bake.hcl).

# 2. Write your token to a private env file (never commit it):
python3 - <<'PY'
import json, os
d = json.load(open(os.path.expanduser('~/.cursor/auth.json')))
with open('/tmp/hikou-demo-env', 'w') as f:
    f.write(f"CURSOR_ACCESS_TOKEN={d['accessToken']}\n")
os.chmod('/tmp/hikou-demo-env', 0o600)
PY

# 3. Run the recording with the token injected:
mocker run --rm -i \
  -v /path/to/tapes-and-output:/work \
  --env-file /tmp/hikou-demo-env \
  hikou-demo-base:latest /bin/bash /work/record_overview.sh

# 4. Delete the env file when done.
rm /tmp/hikou-demo-env
```

Notes:

- `mocker run` detaches early unless you pass `-i`; without it the recording
  dies after a few seconds.
- Request latency varies (1–4s per prediction). Expect to record 1–3 attempts
  and keep the best one — check the hikou log for
  `prediction for "git chec"` before accepting a take.
- The runtime pipeline regenerates `~/.bash_history` with timestamps relative
  to the recording time instead of using `faketime`, so TLS certificate
  validation and token freshness checks both see the real clock.
- In CI (no credentials), the section still records but shows no prediction.
  Either accept that, or upload the locally recorded GIF to the `assets`
  release instead of the CI one.

### Why the git/cargo mocks are neutered in the runtime harness

The demo base image mocks `git` and `cargo` with copies of the mock `claude`
script, so `git --help` prints a hundred lines of Claude CLI help. That text
gets embedded into every Cursor Tab request as context, inflating latency.
The runtime harness replaces them with a no-op mock before recording.
