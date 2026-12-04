import { computed, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { activeKey, settings, type RecordingFormat } from "./store";
import { canSpeak, langName, languageCodes, PROTOCOLS, targetCodes, VOICE_LISTS, voiceLabel } from "./languages";
import { locale } from "./i18n";
import { tw } from "./s2t";
import { caps } from "./platform";
import { current, detectedLang, errorMsg, fileProgress, isRunning, lines, rawLog, speaking, start, status, stop, warnMsg, type Source } from "./stream";

export {
  captureModeOf,
  endpointShared,
  fallbackDevice,
  nextCapture,
  sourceOf,
  withRecording,
  type Capture,
  type SourceKind,
  type SourceSelection,
} from "./source";
import { captureModeOf, endpointShared, fallbackDevice, nextCapture, sourceOf, withRecording, type SourceKind } from "./source";
export { AUDIO_EXT } from "./options";

/**
 * Everything a session needs that is not a window: picking a device or a file, keeping the
 * language pair legal for the protocol, and deciding whether the translation may be spoken.
 *
 * Lives here rather than inside `App.vue` because the phone shell and the desktop window ask
 * for exactly the same answers, and a per-protocol rule written twice is a rule that drifts.
 */
export function useSession(rememberSource = true) {
  // Which path each session listens to is a setting, so the pair from last time comes back on
  // its own. Only the file mode has nothing to remember itself with, so the phone keeps that
  // one in localStorage.
  const fileMode = ref(rememberSource && localStorage.getItem("sourceKind") === "file");
  const micOn = computed(() => !fileMode.value && settings.capMic);
  const systemOn = computed(() => !fileMode.value && settings.capSystem);
  const sourceKind = computed<SourceKind>({
    get: () => captureModeOf({ mic: micOn.value, system: systemOn.value, file: fileMode.value }),
    set: (kind) => {
      fileMode.value = kind === "file";
      if (kind === "file") return;
      settings.capMic = kind !== "system";
      settings.capSystem = kind !== "mic";
    },
  });
  // Only the file mode needs remembering here: the pair of live paths is already a setting, and
  // settings are shared, so mirroring them would write the other shell's choices too.
  if (rememberSource) watch(fileMode, (file) => localStorage.setItem("sourceKind", file ? "file" : "live"));
  const devices = ref<{ id: string; name: string; loopback: boolean }[]>([]);
  /** Each path keeps its own endpoint, so the meeting pair survives a restart. */
  const micDeviceId = computed({
    get: () => settings.capMicDevice,
    set: (id: string) => (settings.capMicDevice = id),
  });
  const systemDeviceId = computed({
    get: () => settings.capSystemDevice,
    set: (id: string) => (settings.capSystemDevice = id),
  });
  /** The endpoint of whichever single path is on — what a one-picker shell reads and writes. */
  const deviceId = computed({
    get: () => (sourceKind.value === "system" ? settings.capSystemDevice : settings.capMicDevice),
    set: (id: string) => {
      if (sourceKind.value === "system") settings.capSystemDevice = id;
      else settings.capMicDevice = id;
    },
  });
  const filePath = ref("");
  const level = ref(0);

  /* ---------- audio devices ---------- */
  // Where loopback is unavailable (Linux), the "system audio" path still lists ordinary inputs:
  // the user routes our recording stream to a monitor source outside the app.
  const loopbackFor = (kind: "mic" | "system") => kind === "system" && caps.value.loopback;
  const option = (d: { id: string; name: string }) => ({ value: d.id, label: d.name });
  const micDevices = computed(() => devices.value.filter((d) => !d.loopback));
  const systemDevices = computed(() => devices.value.filter((d) => d.loopback === caps.value.loopback));
  const visibleDevices = computed(() => (sourceKind.value === "system" ? systemDevices.value : micDevices.value));
  const fileName = computed(() => filePath.value.split(/[\\/]/).pop() ?? "");
  const deviceOptions = computed(() => visibleDevices.value.map(option));
  const micOptions = computed(() => micDevices.value.map(option));
  const systemOptions = computed(() => systemDevices.value.map(option));
  /** Both paths on one endpoint: allowed, but the microphone then hears the far end. */
  const sameEndpoint = computed(() => endpointShared(settings.capMicDevice, settings.capSystemDevice));
  const canStart = computed(() =>
    sourceKind.value === "file"
      ? !!filePath.value
      : sourceKind.value === "mix"
        ? !!settings.capMicDevice && !!settings.capSystemDevice
        : !!deviceId.value
  );

  /** Both paths are switches, so toggling one leaves the other where it was. */
  function toggleCapture(kind: "mic" | "system") {
    const next = nextCapture({ mic: settings.capMic, system: settings.capSystem, file: fileMode.value }, kind);
    settings.capMic = next.mic;
    settings.capSystem = next.system;
    fileMode.value = next.file;
  }

  /** What the backend is asked to open, following whichever paths are on. */
  function buildSource(): Source {
    return withRecording(
      sourceOf(sourceKind.value, settings.capMicDevice, settings.capSystemDevice, filePath.value),
      sourceKind.value === "mic" ? settings.recordMic : settings.recordSystem,
      settings.recordFormat
    );
  }

  async function refreshDevices() {
    devices.value = await invoke("list_devices");
    await pickDefaultDevice();
  }

  async function pickDefaultDevice() {
    if (sourceKind.value === "file") return;
    for (const kind of ["mic", "system"] as const) {
      const on = kind === "mic" ? micOn.value : systemOn.value;
      if (!on) continue;
      const preferred = await invoke<string | null>("default_device", { loopback: loopbackFor(kind) });
      const remembered = kind === "mic" ? settings.capMicDevice : settings.capSystemDevice;
      const chosen = fallbackDevice(devices.value, remembered, loopbackFor(kind), preferred);
      if (kind === "mic") settings.capMicDevice = chosen;
      else settings.capSystemDevice = chosen;
    }
  }

  watch(sourceKind, pickDefaultDevice);

  /** Samples the input meter while a session runs; 0 otherwise, so the bar rests. */
  async function pollLevel() {
    // The command answers peak and rms. Reading it as a number left the bar at NaN, which
    // is why the phone never showed a level and never warned about a muted microphone.
    level.value = isRunning() ? (await invoke<{ peak: number; rms: number }>("input_level")).peak : 0;
  }

  /* ---------- model / languages ---------- */
  const langCodes = computed(() => languageCodes(settings.protocol, settings.model));
  /** Targets the API can serve under a coerced base code, so the picker is wider than
   *  `langCodes` — see languages.ts `TARGET_ONLY`. */
  const reachableTargets = computed(() => targetCodes(settings.protocol, settings.model));
  /** How the source language is set (see PROTOCOLS): some services always detect it. */
  const sourceMode = computed(() => PROTOCOLS[settings.protocol].source);
  watch(sourceMode, (mode) => {
    if (mode === "detected") settings.sourceLang = "auto";
  }, { immediate: true });

  /** The picker matches on both UI languages, so a zh user can still type "japanese". */
  const langOption = (c: string) => ({
    value: c,
    label: langName(c, locale.value),
    note: c,
    keywords: `${langName(c, "zh")} ${langName(c, "zh-TW")} ${langName(c, "en")}`,
  });
  const langOptions = computed(() => langCodes.value.map(langOption));
  const targetOptions = computed(() => reachableTargets.value.map(langOption));
  /** Volcengine wants Chinese or English on one side of every pair (PROTOCOLS `hub`). */
  const hub = computed(() => PROTOCOLS[settings.protocol].hub);
  // A script split counts as its base: that is the code the payload sends, so 繁體 satisfies
  // the hub rule the same way its base language does.
  const onHub = (code: string) =>
    !hub.value.length || hub.value.includes(code) || hub.value.includes(code.split("-")[0]);
  /** Once one side is off the hub, the other side may only offer the hub's languages. */
  const pairableWith = (other: string, options = langOptions.value) =>
    onHub(other) ? options : options.filter((o) => onHub(o.value));
  const sourceLangOptions = computed(() => [
    ...(sourceMode.value === "named" ? [] : [{ value: "auto", label: langName("auto", locale.value) }]),
    ...(sourceMode.value === "detected" ? [] : pairableWith(settings.targetLang)),
  ]);
  const targetLangOptions = computed(() => pairableWith(settings.sourceLang, targetOptions.value));

  // Switching to the smaller model can strand a language it cannot translate into; the
  // session would then be refused server-side, so repair the selection here instead. The
  // pickers keep a pair valid from then on; this covers arriving with one already invalid.
  watch([langCodes, reachableTargets, sourceMode, hub], ([codes, reach, mode]) => {
    const ok = new Set(codes);
    if (settings.sourceLang !== "auto" && !ok.has(settings.sourceLang)) settings.sourceLang = "auto";
    if (!new Set(reach).has(settings.targetLang)) settings.targetLang = ok.has("en") ? "en" : codes[0];
    if (mode === "named" && settings.sourceLang === "auto") settings.sourceLang = settings.targetLang === "zh" ? "en" : "zh";
    if (!onHub(settings.sourceLang) && !onHub(settings.targetLang)) settings.targetLang = hub.value[0];
  }, { immediate: true });

  /** Chinese ⇄ English in one session; only where the protocol can, and then pickers step aside. */
  const canTwoWay = computed(() => PROTOCOLS[settings.protocol].twoWay);
  const twoWay = computed(() => canTwoWay.value && settings.twoWay);

  /* ---------- read aloud ---------- */
  const voiceList = computed(() => PROTOCOLS[settings.protocol].voices);
  const voiceOptions = computed(() =>
    VOICE_LISTS[voiceList.value ?? "qwen"].map((v) => ({
      value: v.id,
      label: voiceLabel(v, locale.value),
      note: locale.value === "en" ? v.descEn : tw(v.descZh, locale.value),
      keywords: `${v.zh} ${v.descZh} ${v.descEn}`,
    }))
  );
  // One `voice` setting serves every list, so each list's pick is parked on the way out and
  // brought back on the way in — a round trip through Volcengine keeps the Qwen voice.
  watch(voiceList, (now, was) => {
    if (was) settings.savedVoices[was] = settings.voice;
    if (!now) return;
    const list = VOICE_LISTS[now];
    const back = settings.savedVoices[now];
    if (back && list.some((v) => v.id === back)) settings.voice = back;
    else if (!list.some((v) => v.id === settings.voice)) settings.voice = list[0].id;
  }, { immediate: true });

  /** True where the interface never returns audio at all (Baidu's TTS is mp3). */
  const speakNever = computed(() => PROTOCOLS[settings.protocol].speaks === "none");

  // Why speaking cannot happen with the current choices, if it cannot. Linux has no way to
  // leave our own playback out of a monitor source, so system audio would hear itself.
  const speakBlocked = computed(() => {
    // Two-way speaks Chinese and English, both always speakable where two-way exists.
    if (!twoWay.value && !canSpeak(settings.protocol, settings.targetLang)) {
      // "Can never speak" and "this target is text-only" look the same to `canSpeak` but
      // deserve different words: only one of them is worth switching language over.
      return speakNever.value ? ("speakNoInterface" as const) : ("speakNoLang" as const);
    }
    if (caps.value.os === "linux" && sourceKind.value === "system") return "speakLinuxSystem" as const;
    return null;
  });

  /* ---------- run ---------- */
  const statusKey = computed(() => {
    if (!activeKey().trim()) return "statusNoKey" as const;
    if (status.value === "error") return "statusError" as const;
    if (status.value === "connecting") return "statusConnecting" as const;
    if (status.value === "stopping") return "statusStopping" as const;
    if (status.value === "connected") return speaking.value ? ("statusListening" as const) : ("statusConnected" as const);
    return "statusIdle" as const;
  });

  /**
   * Starts from whatever the source selection currently holds. `guards` lets the phone shell
   * check a runtime permission before the first frame is captured; the desktop has nothing to
   * ask, so it passes nothing. Returns false when a guard (or a missing key) stopped the run.
   */
  async function toggle(guards?: () => Promise<boolean>): Promise<boolean> {
    if (isRunning()) {
      await stop();
      return true;
    }
    if (!activeKey().trim()) return false;
    if (guards && !(await guards())) return false;
    await start(buildSource(), settings.speak && !speakBlocked.value);
    return true;
  }

  return {
    sourceKind, devices, deviceId, micDeviceId, systemDeviceId, micOptions, systemOptions,
    micOn, systemOn, sameEndpoint, toggleCapture, buildSource,
    filePath, level, fileName, deviceOptions, canStart,
    refreshDevices, pickDefaultDevice, pollLevel,
    langCodes, sourceMode, langOptions, sourceLangOptions, targetLangOptions, hub, canTwoWay, twoWay,
    voiceList, voiceOptions, speakBlocked, speakNever, statusKey,
    toggle,
  };
}

export type Session = ReturnType<typeof useSession>;

/**
 * One session for the phone shell, created at module level: the mobile components
 * (top-bar chip, source drawer, run page, permission pages) all need the same refs, and
 * prop-drilling a composable through five sheets buys nothing. The desktop creates its
 * own instance with useSession(false), sharing the rules but keeping its tab transient.
 */
export const session: Session = useSession();

/** The stream the run button drives; re-exported so a view imports its data from one place. */
export { current, detectedLang, errorMsg, fileProgress, isRunning, lines, rawLog, speaking, status, warnMsg, saveAs } from "./stream";
export { t } from "./i18n";
