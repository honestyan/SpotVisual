"""Timestamped lyric draft worker. Only the cloud mode sends audio. Run with --self-test for offline checks."""

import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
import urllib.error
import urllib.request
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, replace


RATE = 16000
MAX_SECONDS = 90 * 60
MAX_LINES = 2000
MAX_LINE_CHARS = 400
MAX_JSON_BYTES = 2 * 1024 * 1024
GOOD = 0.63
# Sections decoded at once. More than two gave no extra speed on an 8-core CPU, only more memory use.
WORKERS = 2
PROGRESS = sys.stdout
DEMUCS_CHECKPOINT = "955717e8-8726e21a.th"


def progress(message):
    print(json.dumps({"message": message}), file=PROGRESS, flush=True)


@dataclass(frozen=True)
class Line:
    start_ms: int
    end_ms: int
    text: str
    confidence: float


def windows(end, length, overlap, start=0):
    while start < end:
        stop = min(end, start + length)
        yield start, stop
        if stop == end:
            break
        start = stop - overlap


def gaps(lines, duration):
    cursor = 0
    for line in sorted(lines, key=lambda line: line.start_ms):
        if line.confidence < GOOD:
            continue
        if line.start_ms - cursor >= 2000:
            yield cursor, line.start_ms
        cursor = max(cursor, line.end_ms)
    if duration - cursor >= 2000:
        yield cursor, duration


def time_range(origin, limit, start, end):
    if not (math.isfinite(start) and math.isfinite(end)):
        return None
    first = min(limit, origin + max(0, round(start * 1000)))
    last = min(limit, origin + max(0, round(end * 1000)))
    return (first, last) if last - first >= 120 else None


def terms(text):
    return re.findall(r"[^\W_]+", unicodedata.normalize("NFKC", text).casefold())


def unreliable_text(text, confidence, compression):
    words = terms(text)
    if not words or len(text) > MAX_LINE_CHARS:
        return True
    phrase = " ".join(words)
    if phrase.startswith(("subtitles by ", "subtítulos por ", "sous titres par ", "amara org")):
        return True
    if confidence < GOOD and phrase in {
        "thanks for watching", "thank you for watching", "please subscribe",
        "like and subscribe", "thanks for listening", "music playing", "applause",
        "gracias por ver", "merci d avoir regardé", "ご視聴ありがとうございました", "字幕由",
    }:
        return True
    if re.fullmatch(r"[\[(（【].*[\])）】]", text):
        return True
    # Catch decoder loops even in languages without spaces. Leave short musical repetitions alone.
    compact = "".join(words)
    return compression > 2.8 or bool(re.search(r"(.{1,30})\1{7,}", compact))


def rms(samples):
    return math.sqrt(max(0.0, float(samples @ samples) / max(1, len(samples))))


def transcribe(model, samples, start, end, retry=False):
    if len(samples) < RATE // 5:
        return
    if retry:
        level = rms(samples)
        if 0 < level < 0.045:
            samples = (samples * min(4, 0.045 / level)).clip(-1, 1)
    # language=None encodes the audio twice. With multilingual, the language is detected from the
    # encoding used for the words, and "en" is only a placeholder.
    segments, _ = model.transcribe(
        samples, task="transcribe", language="en", multilingual=True, vad_filter=False,
        condition_on_previous_text=False, word_timestamps=True,
        temperature=0, beam_size=5, no_speech_threshold=None,
        max_new_tokens=192, log_progress=False,
    )
    for segment in segments:
        words = segment.words or ()
        timed_words = [word for word in words if word.end > word.start]
        log_score = min(1, max(0, 1 + segment.avg_logprob / 1.8))
        word_score = median(word.probability for word in timed_words) if timed_words else log_score
        support = 0.25 * log_score + 0.10 * (1 - segment.no_speech_prob)
        confidence = 0.65 * word_score + support
        minimum = (0.58 if retry else 0.46) if timed_words else GOOD
        if (not math.isfinite(confidence) or confidence < minimum
                or (segment.no_speech_prob > 0.65 and log_score < 0.45)
                or unreliable_text(segment.text.strip(), confidence, segment.compression_ratio)):
            continue
        # Keep decoded words with zero-length alignment in their neighboring phrase.
        groups = []
        if timed_words and all(math.isfinite(word.start) and math.isfinite(word.end) for word in words):
            group = []
            last = words[0].start
            for word in words:
                if group and word.start - last >= 0.9:
                    groups.append(group)
                    group = []
                group.append(word)
                last = word.end
            groups.append(group)
        if groups and all(group[-1].end > group[0].start for group in groups):
            pieces = [(group[0].start, group[-1].end, "".join(word.word for word in group),
                       0.65 * median(word.probability for word in group) + support) for group in groups]
        else:
            pieces = [(segment.start, segment.end, segment.text, confidence)]
        for left, right, text, score in pieces:
            text = " ".join(text.split())
            span = time_range(start, end, left, right)
            if (not span or not math.isfinite(score) or score < (0.58 if retry else 0.46)
                    or unreliable_text(text, score, 0)):
                continue
            first, last = ((ms - start) * RATE // 1000 for ms in span)
            if rms(samples[first:last]) < 0.00015:
                continue
            yield Line(*span, text, score)

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None  # Never carry the key or the audio to another address.

def cloud_request(path, body=None, kind=None):
    headers = {"Content-Type": kind} if kind else {}
    if key := os.environ.get("SPOTVISUAL_CLOUD_KEY"):
        headers["Authorization"] = f"Bearer {key}"
    request = urllib.request.Request(os.environ["SPOTVISUAL_CLOUD_URL"] + path, body, headers)
    opener = urllib.request.build_opener(NoRedirect)
    deadline = time.monotonic() + 120
    while True:
        try:
            with opener.open(request, timeout=90) as reply:
                return json.loads(reply.read(MAX_JSON_BYTES))
        except urllib.error.HTTPError as error:
            detail = error.read(2048).decode("utf-8", "replace")
            wait = re.search(r"after (\d+)\s*s", detail) or re.fullmatch(r"(\d+)", error.headers.get("Retry-After", ""))
            wait = max(1, int(wait[1])) if wait else 2
            if error.code not in (429, 503) or time.monotonic() + wait > deadline:
                raise RuntimeError(f"The AI service returned HTTP {error.code}: {detail[:300]}") from error
            time.sleep(wait)
        except OSError as error:
            raise RuntimeError(f"Could not reach the AI service: {error}") from error
        except ValueError as error:
            raise RuntimeError("The AI service did not return JSON.") from error

def cloud_model():
    # ponytail: 9Router lists its speech models here; add a setting when another service is needed.
    try:
        return cloud_request("/models/stt")["data"][0]["id"]
    except (LookupError, TypeError) as error:
        raise RuntimeError("The AI service lists no speech-to-text model.") from error

def cloud_text(ffmpeg, name, pcm):
    mp3 = subprocess.run([ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "s16le", "-ar", str(RATE), "-ac", "1",
                          "-i", "pipe:0", "-b:a", "64k", "-f", "mp3", "pipe:1"],
                         input=pcm.tobytes(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True).stdout
    mark = uuid.uuid4().hex
    body = (f'--{mark}\r\nContent-Disposition: form-data; name="model"\r\n\r\n{name}\r\n'
            f'--{mark}\r\nContent-Disposition: form-data; name="file"; filename="section.mp3"\r\n'
            "Content-Type: audio/mpeg\r\n\r\n").encode() + mp3 + f"\r\n--{mark}--\r\n".encode()
    reply = cloud_request("/audio/transcriptions", body, f"multipart/form-data; boundary={mark}")
    text = reply.get("text") if isinstance(reply, dict) else None
    if not isinstance(text, str):
        raise RuntimeError("The AI service returned no text.")
    return " ".join(text.split())

def align(model, samples, text):
    """Time known words against the audio, without searching for words."""
    from faster_whisper.audio import pad_or_trim
    from faster_whisper.tokenizer import Tokenizer
    features = model.feature_extractor(samples)
    encoded = model.encode(pad_or_trim(features))
    language = model.model.detect_language(encoded)[0][0][0][2:-2]
    tokenizer = Tokenizer(model.hf_tokenizer, True, task="transcribe", language=language)
    tokens = tokenizer.encode(" " + text)
    if len(tokens) > 400:  # More than anyone sings in one section: a repetition loop.
        return []
    words = model.find_alignment(tokenizer, [tokens], encoded, min(features.shape[-1], 3000))[0]
    return [(float(word["start"]), float(word["end"]), word["word"], float(word["probability"])) for word in words]

def cloud_lines(words, start, end):
    groups = [[]]
    for word in words:
        group = groups[-1]
        text = "".join(item[2] for item in group).strip()
        tail = text.rstrip("\"'”’」』)")[-1:]
        if group and (tail in tuple(".!?。！？") or (tail in tuple(",;:，、") and len(text) >= 18)
                      or (len(text) >= 60 and word[2].startswith(" ")) or word[0] - group[-1][1] >= 0.9):
            groups.append([])
        groups[-1].append(word)
    for index, group in enumerate(groups if words else []):
        text = "".join(word[2] for word in group).strip()
        score = sum(word[3] for word in group) / len(group)
        # Silence around a line is counted into its words: the line starts after the last long one.
        first = max(group[0][0], group[0][1] - 1)
        first = max([first, *(word[1] - 1 for word in group[:-1] if word[1] - word[0] > 3)])
        span = time_range(start, end, first, min(group[-1][1], group[-1][0] + 2.5))
        # Words cut in half at the edges of a section are often misheard; the next section has them whole.
        minimum = 0.3 if index in (0, len(groups) - 1) else 0.1
        if span and score >= minimum and not unreliable_text(text, score, 0):
            yield Line(*span, text, score)

def transcribe_all(pool, model, message, spans, samples, retry=False):
    return collect(pool, message, spans,
                   lambda span: list(transcribe(model, samples(*span), *span, retry=retry)))

def collect(pool, message, spans, work):
    results = pool.map(work, spans)
    lines = []
    for index in range(1, len(spans) + 1):
        progress(f"{message} {index}/{len(spans)}")
        lines.extend(next(results))
    return merge(lines)

def overlap(a, b):
    return max(0, min(a.end_ms, b.end_ms) - max(a.start_ms, b.start_ms))


def same_line(a, b):
    shared = overlap(a, b)
    short = min(a.end_ms - a.start_ms, b.end_ms - b.start_ms)
    first, second = terms(a.text), terms(b.text)
    if first == second:
        return shared >= short * 0.35 or (abs(a.start_ms - b.start_ms) < 320
                                          and abs(a.end_ms - b.end_ms) < 650)
    short_text, long_text = sorted((" ".join(first), " ".join(second)), key=len)
    return (shared >= short * 0.65 and len(short_text) >= 6
            and f" {short_text} " in f" {long_text} ")


def conflict(a, b):
    return (a.start_ms == b.start_ms
            or overlap(a, b) >= 0.60 * min(a.end_ms - a.start_ms, b.end_ms - b.start_ms))


def merge(lines):
    result = []
    active = []
    for line in sorted(lines, key=lambda item: item.start_ms):
        keep = []
        for previous in active:
            if previous.end_ms < line.start_ms - 650:
                result.append(previous)
            else:
                keep.append(previous)
        active = keep
        matches = [previous for previous in active if same_line(previous, line)]
        clashes = [previous for previous in active if previous not in matches and conflict(previous, line)]
        if clashes and max(previous.confidence for previous in clashes) + 0.12 >= line.confidence:
            continue
        if matches and max(previous.confidence + (0.04 if len(previous.text) >= len(line.text) else -0.04)
                           for previous in matches) >= line.confidence:
            continue
        active = [previous for previous in active if previous not in matches and previous not in clashes]
        active.append(line)
    return sorted(result + active, key=lambda line: line.start_ms)


def combine(baseline, mixed, vocal=()):
    # A retry can add a clean missing line, but not rewrite a conflicting baseline line.
    # Agreement between independent inputs is stronger evidence than either score alone.
    candidates = merge([*mixed, *vocal])
    anchors = iter(baseline)
    pending = next(anchors, None)
    nearby = []
    accepted = []
    for line in candidates:
        while pending is not None and pending.start_ms < line.end_ms + 650:
            nearby.append(pending)
            pending = next(anchors, None)
        nearby = [original for original in nearby if original.end_ms > line.start_ms - 650]
        if any(same_line(original, line) or conflict(original, line) for original in nearby):
            continue
        if line.confidence < GOOD and not (
            any(same_line(line, other) for other in mixed)
            and any(same_line(line, other) for other in vocal)
        ):
            continue
        accepted.append(line)
    return sorted([*baseline, *accepted], key=lambda line: line.start_ms)


def mono(pcm, start, end):
    samples = pcm[start * RATE // 1000:end * RATE // 1000].astype("float32")
    samples /= 32768
    return samples


def retry_windows(pcm, lines, duration, window_count):
    candidates = []
    for left, right in gaps(lines, duration):
        for start, end in windows(min(duration, right + 750), 9000, 1500, max(0, left - 750)):
            samples = mono(pcm, start, end)
            levels = [rms(samples[i:i + RATE // 2]) for i in range(0, len(samples), RATE // 2)]
            peak = max(levels)
            if peak < 0.0003:
                continue
            # Prefer gaps with changing energy or quiet singing over stationary loud accompaniment.
            priority = (peak - median(levels)) / peak + (0.25 if peak < 0.08 else 0)
            candidates.append((priority, start, end))
    # ponytail: bound retry cost by track length; a future vocal activity ranker could prioritize better.
    selected = sorted(candidates, reverse=True)[:max(3, (window_count + 1) // 2)]
    return sorted((start, end) for _, start, end in selected)


def decode(np, ffmpeg, source, rate, channels):
    formats = "aac,ac3,aiff,ape,asf,au,caf,eac3,flac,matroska,mov,mp3,ogg,tta,wav,webm,wv"
    command = [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", "-xerror",
               "-protocol_whitelist", "file,pipe", "-format_whitelist", formats,
               "-i", str(source), "-map", "0:a:0", "-ac", str(channels), "-ar", str(rate),
               "-t", str(MAX_SECONDS + 1), "-f", "s16le", "pipe:1"]
    # Python owns the pipe reader and unnamed scratch file, so cancellation stops decode and frees disk.
    with tempfile.TemporaryFile() as errors, tempfile.TemporaryFile() as out:
        with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=errors) as ff:
            try:
                shutil.copyfileobj(ff.stdout, out, 1024 * 1024)
            except BaseException:
                ff.kill()
                raise
            if ff.wait():
                errors.seek(0)
                detail = errors.read(2048).decode("utf-8", "replace").strip()
                raise RuntimeError(f"FFmpeg could not decode local audio: {detail}")
        out.flush()
        frames = out.tell() // (2 * channels)
        if frames > rate * MAX_SECONDS:
            raise RuntimeError(f"Audio exceeds the {MAX_SECONDS // 60}-minute transcription limit.")
        if not frames:
            raise RuntimeError("Audio contains no decodable samples.")
        shape = (frames, channels) if channels > 1 else (frames,)
        return np.memmap(out, dtype="<i2", mode="r", shape=shape)


def load_whisper():
    try:
        import numpy as np
        from faster_whisper import WhisperModel
        from faster_whisper.utils import download_model
    except ImportError as exc:
        raise RuntimeError("Install faster-whisper>=1.1 in the selected Python environment.") from exc
    name = os.environ.get("SPOTVISUAL_WHISPER_MODEL", "small")
    path = Path(name).expanduser()
    try:
        if not path.is_dir():
            path = Path(download_model(name, local_files_only=True))
    except Exception as exc:
        raise RuntimeError(f"Whisper model '{name}' is not cached. Pre-download it or set "
                           "SPOTVISUAL_WHISPER_MODEL to a local model directory.") from exc
    if not (path / "tokenizer.json").is_file():
        raise RuntimeError(f"Whisper model '{path}' is missing tokenizer.json; install a complete local model.")
    model = WhisperModel(str(path.resolve()), device="cpu", compute_type="int8", local_files_only=True,
                         cpu_threads=max(1, min(os.cpu_count() or 1, 8) // WORKERS), num_workers=WORKERS)
    if not model.model.is_multilingual:
        raise RuntimeError("Choose a multilingual Whisper model, not an English-only checkpoint.")
    return np, model


def load_demucs():
    try:
        import torch
        from demucs.apply import apply_model
        from demucs.states import load_model
        from julius import resample_frac
    except (ImportError, OSError) as exc:
        raise RuntimeError(f"Recovery requires Demucs and CPU-compatible PyTorch dependencies: {exc}") from exc
    custom = os.environ.get("SPOTVISUAL_DEMUCS_MODEL")
    checkpoint = (Path(custom).expanduser() if custom else
                  Path(torch.hub.get_dir()) / "checkpoints" / DEMUCS_CHECKPOINT)
    if not checkpoint.is_file():
        raise RuntimeError(f"Recovery requires a local Demucs checkpoint: {checkpoint}. "
                           "Install htdemucs or set SPOTVISUAL_DEMUCS_MODEL to a trusted local .th file.")
    if not custom:
        digest = hashlib.sha256()
        with checkpoint.open("rb") as source:
            for chunk in iter(lambda: source.read(1024 * 1024), b""):
                digest.update(chunk)
        if not digest.hexdigest().startswith("8726e21a"):
            raise RuntimeError("Cached htdemucs checkpoint failed its checksum; reinstall the official checkpoint.")
    # Demucs checkpoints contain Python objects. Use only the official checkpoint or a trusted override.
    separator = load_model(torch.load(checkpoint, map_location="cpu", weights_only=False)).eval()
    if ("vocals" not in separator.sources or separator.audio_channels not in (1, 2)
            or not 8000 <= separator.samplerate <= 48000):
        raise RuntimeError("Demucs checkpoint must support a vocals stem and mono or stereo audio at 8–48 kHz.")
    torch.set_num_threads(min(os.cpu_count() or 1, 8))
    separating = threading.Lock()  # One separation at a time: it already uses every thread.

    def vocals(pcm, start, end):
        rate = separator.samplerate
        first = max(0, (start - 1500) * rate // 1000)
        last = (end + 1500) * rate // 1000
        samples = torch.from_numpy(pcm[first:last].astype("float32")).reshape(-1, separator.audio_channels).T
        samples /= 32768
        reference = samples.mean(dim=0)
        center = reference.mean()
        scale = reference.std(unbiased=False).clamp_min(1e-8)
        with separating, torch.inference_mode():
            stems = apply_model(separator, ((samples - center) / scale)[None],
                                device="cpu", shifts=0, split=True, progress=False)
            stem = stems[0, separator.sources.index("vocals")].mean(dim=0) * scale
            converted = resample_frac(stem, rate, RATE).numpy()
        trim = start * RATE // 1000 - first * RATE // rate
        return converted[trim:trim + (end - start) * RATE // 1000]

    return separator.samplerate, separator.audio_channels, vocals


def write_result(lines, output, temp):
    if len(lines) > MAX_LINES:
        raise RuntimeError(f"Lyric draft exceeds the {MAX_LINES}-line limit.")
    data = json.dumps([{"start_ms": line.start_ms, "end_ms": line.end_ms, "text": line.text}
                       for line in lines], ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(data) > MAX_JSON_BYTES:
        raise RuntimeError("Lyric draft exceeds the 2 MiB output limit.")
    pending = temp / "lyrics.json"
    pending.write_bytes(data)
    pending.replace(output)


def run(source, output, mode):
    if mode not in ("standard", "recover", "cloud"):
        raise RuntimeError("Transcription mode must be 'standard', 'recover' or 'cloud'.")
    source = Path(source).resolve(strict=True)
    output = Path(output).absolute()
    if not source.is_file() or source == output.resolve() or (output.exists() and source.samefile(output)):
        raise RuntimeError("Choose a local audio file and a separate output path.")
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("Install FFmpeg and make 'ffmpeg' available on PATH.")
    recovery = None
    if mode == "cloud":
        progress("Contacting the AI service")
        name = cloud_model()
    if mode == "recover":
        progress("Loading local Demucs model")
        recovery = load_demucs()
    progress("Loading local Whisper model")
    np, model = load_whisper()
    with (tempfile.TemporaryDirectory(prefix="spotvisual-lyrics-", dir=output.parent) as directory,
          ThreadPoolExecutor(WORKERS) as pool):
        temp = Path(directory)
        progress("Decoding local audio")
        pcm = decode(np, ffmpeg, source, RATE, 1)
        duration = len(pcm) * 1000 // RATE
        sections = list(windows(duration, 25000, 5000))
        from_mix = lambda start, end: mono(pcm, start, end)
        if mode == "cloud":
            def section(span):
                text = cloud_text(ffmpeg, name, pcm[span[0] * RATE // 1000:span[1] * RATE // 1000])
                return list(cloud_lines(align(model, from_mix(*span), text), *span)) if text else []

            lines = collect(pool, f"Transcribing with {name}, section", sections, section)
            write_result(lines, output, temp)
            progress(f"Draft ready: {len(lines)} timed lyric lines")
            return
        baseline = transcribe_all(pool, model, "Transcribing section", sections, from_mix)
        retries = retry_windows(pcm, baseline, duration, len(sections))
        mixed = transcribe_all(pool, model, "Retrying quiet or missing section", retries, from_mix, retry=True)
        vocal = []
        if recovery and retries:
            rate, channels, vocals = recovery
            progress("Decoding audio for local vocal separation")
            stereo = decode(np, ffmpeg, source, rate, channels)
            vocal = transcribe_all(pool, model, "Separating and transcribing vocals", retries,
                                   lambda start, end: vocals(stereo, start, end), retry=True)
        lines = combine(baseline, mixed, vocal)
        write_result(lines, output, temp)
        progress(f"Draft ready: {len(lines)} timed lyric lines")


def self_test():
    assert list(windows(49000, 25000, 5000)) == [(0, 25000), (20000, 45000), (40000, 49000)]
    assert time_range(20000, 25000, -0.2, 6.2) == (20000, 25000)
    assert time_range(20000, 25000, 6, 7) is None
    first = Line(20400, 21800, "On my way!", 0.74)
    dupe = Line(20500, 22000, "On my way.", 0.85)
    repeats = replace(first, start_ms=27500, end_ms=28500)
    weak = Line(23500, 24600, "Uncertain", 0.53)
    assert merge([repeats, dupe, first]) == [dupe, repeats]
    assert list(gaps([weak, dupe, repeats], 31000)) == [(0, 20500), (22000, 27500), (28500, 31000)]
    retry = Line(24000, 24900, "Cross the river", 0.71)
    clash = replace(repeats, text="Different words", confidence=0.99)
    assert combine([dupe, repeats], [clash, retry]) == [dupe, retry, repeats]
    uncertain = replace(retry, confidence=0.59)
    assert combine([dupe, repeats], [uncertain]) == [dupe, repeats]
    assert combine([dupe, repeats], [uncertain], [uncertain]) == [dupe, uncertain, repeats]
    words = [(0, 9, " Oh", 0.5), (9, 21, " hello", 0.5), (21, 21.5, " there.", 0.5), (21.5, 22, " He", 0.5),
             (22, 22.3, " said,", 0.5), (22.3, 22.6, " Son,", 0.5), (22.6, 24, " run.", 0.5), (24, 25, " mumble", 0.1)]
    assert list(cloud_lines(words, 40000, 65000)) == [
        Line(60000, 61500, "Oh hello there.", 0.5), Line(61500, 64000, "He said, Son, run.", 0.5)]
    assert list(cloud_lines([], 0, 25000)) == []
    progress("Offline transcription self-test passed")


def main(args):
    if args == ["--self-test"]:
        self_test()
    elif len(args) == 3:
        with contextlib.redirect_stdout(sys.stderr):
            run(*args)
    else:
        raise RuntimeError("Usage: transcribe.py AUDIO OUTPUT (standard|recover|cloud), or --self-test")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except Exception as error:
        detail = " ".join(str(error).split()) or type(error).__name__
        progress(f"Transcription failed: {detail[:2048]}")
        sys.exit(1)
