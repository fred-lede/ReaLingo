`ggml-silero-v5.1.2.bin` is the Silero VAD 5.1.2 model converted for whisper.cpp,
downloaded from https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin.
SHA-256: `29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf`.
It is distributed under the MIT license in `SILERO-VAD-LICENSE.txt`.

MP3 recording uses `rusty_mp3` 1.0.5 from https://crates.io/crates/rusty_mp3.
Its Apache-2.0 license is included in `RUSTY-MP3-LICENSE.txt`.

`speaker/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.int8.onnx` is the 3D Speaker
speaker-embedding model behind 講者辨識, int8-quantised from the published fp32 file so it costs
9.7 MB instead of 39.6 MB. Provenance, the exact quantisation, the measured score agreement and
the license are in `SPEAKER-MODEL-NOTICE.txt`.
