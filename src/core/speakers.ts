// What the speaker sheet can ask the backend for. Thin on purpose: the rules (what may be
// stored, how long a sample must be, who a label maps to) live in Rust, and this file only
// names the calls and their shapes so the component reads as intent.
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { Settings } from "./store";

/** One recording of one person's voice, as stored on disk. */
export interface SpeakerSample {
  id: string;
  /** Relative to the roster folder — the app never needs the absolute path. */
  file: string;
  source: "file" | "segment";
  startMs: number;
  endMs: number;
  durationMs: number;
  createdAt: number;
}

/** A person and every sample that stands for their voice. */
export interface SpeakerProfile {
  id: string;
  name: string;
  createdAt: number;
  samples: SpeakerSample[];
}

/** A live stretch of audio the app labelled, enough to draw and cut it. */
export interface SegmentInfo {
  startMs: number;
  endMs: number;
  durationMs: number;
  peaks: number[];
}

export interface AudioInfo {
  durationMs: number;
  peaks: number[];
}

export interface RecordingFile {
  name: string;
  path: string;
  modifiedAt: number;
}

export interface AssignResult {
  name: string;
  profile: SpeakerProfile | null;
  relabeled: number[];
}

/** Where a new sample comes from: a chosen stretch of a file, or a live segment by its id. */
export type SampleSource =
  | { kind: "file"; path: string; startMs: number; endMs: number }
  | { kind: "segment"; segmentId: number; startMs?: number; endMs?: number };

export function listSpeakers(): Promise<SpeakerProfile[]> {
  return invoke("list_speakers");
}

/**
 * Add a sample for `name`, creating the person if they are new. `settings` carries the speaker
 * model folder — the backend has no copy of its own, so the app passes what it shows.
 */
export function saveSpeakerSample(name: string, source: SampleSource, settings: Settings): Promise<SpeakerProfile> {
  rosterRev.value += 1;
  return invoke("save_speaker_sample", { name, source, settings });
}

/** Name the voice behind one live segment; null puts the anonymous label back. */
export function assignSpeaker(segmentId: number, name: string | null, settings: Settings): Promise<AssignResult> {
  rosterRev.value += 1;
  return invoke("assign_speaker", { segmentId, name, settings });
}

export function segmentInfo(segmentId: number): Promise<SegmentInfo> {
  return invoke("speaker_segment_info", { segmentId });
}

export function audioInfo(path: string, buckets?: number): Promise<AudioInfo> {
  return invoke("audio_info", { path, buckets });
}

/** The app's own recordings, newest first — the list the picker opens with. */
export function recordings(): Promise<RecordingFile[]> {
  return invoke("list_recordings");
}

export function playSnippet(sampleId: string): Promise<void> {
  return invoke("play_snippet", { sampleId });
}

/**
 * Hear a stretch before saving it as someone's sample. The same source the save would take, so
 * what plays is what gets kept; `stopSnippet` stops it as well as a roster snippet.
 */
export function previewSource(source: SampleSource): Promise<void> {
  return invoke("preview_source", { source });
}

export function stopSnippet(): Promise<void> {
  return invoke("stop_snippet");
}

export function renameSpeaker(id: string, name: string): Promise<SpeakerProfile> {
  rosterRev.value += 1;
  return invoke("rename_speaker", { id, name });
}

export function deleteSpeaker(id: string): Promise<void> {
  rosterRev.value += 1;
  return invoke("delete_speaker", { id });
}

export function deleteSample(speakerId: string, sampleId: string): Promise<void> {
  rosterRev.value += 1;
  return invoke("delete_sample", { speakerId, sampleId });
}

/** Remember which recording a session made, once capture has named it. */
export function setSessionRecording(sessionId: string, file: string): Promise<void> {
  return invoke("history_set_recording", { id: sessionId, file });
}

/**
 * What the sheet or a stream label is asking to be cut: a stretch of the running session, or a
 * plain open to crop a file. One request at a time, because App.vue mounts a single picker — a
 * second request while one is open would be lost.
 */
export interface CropRequest {
  /** Set when adding a sample to someone already in the roster. */
  name?: string;
  /** A stretch of the running session rather than a file on disk. */
  segmentId?: number;
}

export const cropRequest = ref<CropRequest | null>(null);

export function requestCrop(request: CropRequest) {
  cropRequest.value = request;
}

export function closeCrop() {
  cropRequest.value = null;
}

/**
 * Bumped by every call that can change the roster. The sheet watches it, so a sample created
 * in the crop window appears in the list the moment the window closes.
 */
export const rosterRev = ref(0);
