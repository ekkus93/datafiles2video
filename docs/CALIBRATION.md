# Calibrating against YouTube (SPEC §11.3)

`simulate` only imitates YouTube. This procedure checks the real thing, and
the results decide the defaults (SPEC §17 Q1, Q3, Q5, Q6).

## 1. Make test videos

Each test video encodes its own 2 MB random file, so the results stay apart:

```sh
cargo build --release
C=calibration/$(date +%F); mkdir -p $C; cd $C
gen() { name=$1; shift; mkdir -p $name
        head -c 2000000 /dev/urandom > $name/$name.bin
        ../../target/release/df2v -q --json encode $name/$name.bin -o $name "$@" > $name/encode.json; }
gen g4-1080   --codec grid
gen g6-1080   --codec grid --grid-block-px 6
gen g8-1080   --codec grid --grid-block-px 8
gen g4l4-1080 --codec grid --grid-levels 4
gen qr-1080   --codec qr
gen g4-2160   --codec grid --resolution 2160p
gen g8-2160   --codec grid --resolution 2160p --grid-block-px 8
```

`calibration/` is in `.gitignore`. Keep the `.bin` files: they're what the
decoded files are compared against.

## 2. Upload

- Upload each `*.df2v.mp4` as **unlisted**. The title is up to you; use the
  folder name (e.g. `g4-1080`) to keep track.
- Wait until YouTube finishes **all** processing, including the HD/4K
  versions. That can take an hour or more after the upload says it's done.
  Check that the quality menu offers 1080p, or 2160p for the 4K videos.

## 3. Download

List the formats, then download the best video-only stream of each kind.
YouTube usually offers AVC (`avc1`), VP9 (`vp09`) and sometimes AV1 (`av01`);
test each one, because the decoder may meet any of them:

```sh
yt-dlp -F <URL>
yt-dlp -f 'bv*[vcodec^=avc1]' -o 'g4-1080/yt-avc.%(ext)s' <URL>
yt-dlp -f 'bv*[vcodec^=vp09]' -o 'g4-1080/yt-vp9.%(ext)s' <URL>
yt-dlp -f 'bv*[vcodec^=av01]' -o 'g4-1080/yt-av1.%(ext)s' <URL>   # if offered
```

## 4. Decode and compare

Each downloaded file is compared with the `.bin` of its own folder:

```sh
for d in g4-1080 g6-1080 g8-1080 g4l4-1080 qr-1080 g4-2160 g8-2160; do
  for f in $d/yt-*; do
    [ -f "$f" ] || continue
    ffprobe -v error -show_entries stream=codec_name,width,height,bit_rate:format=bit_rate -of compact "$f"
    ../../target/release/df2v --json --stats decode "$f" -o "$f.out" --force > "$f.json"; echo "$f exit $?"
    cmp "$d/$d.bin" "$f.out" && echo "$f identical"
    rm -f "$f.out"
  done
done
```

Write down for each video and format: codec, resolution, actual bitrate,
pass or fail, packet loss and recovery margin (from the JSON).

## 5. Feed back

- Set the `simulate` profile bitrates (`crates/df2v-core/src/simulate.rs`,
  `builtin_profiles`) to what YouTube actually delivered, so `simulate`
  predicts real uploads.
- Choose the default cell size, levels and resolution from the results, and
  update SPEC §8.3.1 and §17.
- Record the results below, with the date: YouTube changes its encoders.

## Results

*(none yet)*
