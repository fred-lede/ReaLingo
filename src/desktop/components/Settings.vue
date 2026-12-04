<script setup lang="ts">
import { computed, ref, watch, toRaw, onMounted } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { activeKey, keyringOk, REGION_ID, setActiveKey, settings, type Protocol, type Region, type TranslationPace } from "../../core/store";
import { isRunning } from "../../core/stream";
import { ASR_MODELS, PRESETS, PROTOCOLS, type Vendor } from "../../core/languages";
import { visibleServerAsr } from "../../core/server-asr";
import { relayAsrConfig, relayAsrSelect, type RelayAsrTarget } from "../../core/relay-asr";
import { t } from "../../core/i18n";
import Hotwords from "../../shared/Hotwords.vue";
import Picker from "./Picker.vue";
import { VENDOR_LOGO } from "../../shared/vendorLogos";
import Sheet from "../../shared/Sheet.vue";
import GlossaryEditor from "./GlossaryEditor.vue";

defineEmits<{ close: [] }>();

const endpoint = ref("");
const hostOs = ref("");
const hostArch = ref("");
onMounted(async () => {
  const platform = await invoke<{ os: string; arch: string }>("platform");
  hostOs.value = platform.os;
  hostArch.value = platform.arch;
  if (platform.os === "linux" || (platform.os === "macos" && platform.arch !== "aarch64") || (platform.os === "windows" && platform.arch !== "x86_64")) settings.mode = "remote";
});
const localAllowed = computed(() => hostOs.value === "windows" && hostArch.value === "x86_64" || (hostOs.value === "macos" && hostArch.value === "aarch64"));
const modeOptions = computed(() => [
  { value: "remote", label: t("modeRemote") },
  ...(localAllowed.value ? [{ value: "local", label: t("modeLocal") }] : []),
]);
const modePick = computed({ get: () => settings.mode, set: (value: string) => { if (value !== "local" || localAllowed.value) settings.mode = value as "remote" | "local"; } });
const paceOptions = computed(() => [
  { value: "fast", label: t("paceFast") },
  { value: "complete", label: t("paceComplete") },
]);
const pacePick = computed({ get: () => settings.translationPace, set: (value: string) => { settings.translationPace = value as TranslationPace; } });
const speakerEnvPick = computed({ get: () => settings.speakerEnvironment, set: (value: string) => { settings.speakerEnvironment = value as "on-site" | "online"; } });
const speakerGranPick = computed({ get: () => settings.speakerGranularity, set: (value: string) => { settings.speakerGranularity = value as "vad" | "turn"; } });
const asrEngineOptions = computed(() => [
  { value: "whisper", label: "Whisper" },
  { value: "sensevoice", label: "SenseVoice" },
]);
// The explicit switch: empty until the user picks one, then it wins over the
// "which path is filled in" fallback in `asr_backend()`.
const asrEnginePick = computed({
  get: () => settings.asrEngine || (settings.sensevoiceModelPath ? "sensevoice" : "whisper"),
  set: (value: string) => {
    settings.asrEngine = value as "whisper" | "sensevoice";
  },
});
async function chooseModel(kind: "whisper" | "sensevoice" | "translation") {
  if (kind === "sensevoice") {
    const dir = await openDialog({ multiple: false, directory: true });
    if (typeof dir === "string") {
      settings.sensevoiceModelPath = dir;
      settings.asrEngine = "sensevoice";
    }
    return;
  }
  const path = await openDialog({ multiple: false, directory: false, filters: [{ name: kind === "whisper" ? "Whisper model" : "GGUF model", extensions: [kind === "whisper" ? "bin" : "gguf"] }] });
  if (typeof path === "string") {
    settings[kind === "whisper" ? "whisperModelPath" : "translationModelPath"] = path;
    if (kind === "whisper") settings.asrEngine = "whisper";
  }
}

async function chooseSpeakerModel() {
  const dir = await openDialog({ multiple: false, directory: true });
  if (typeof dir === "string") settings.speakerModelPath = dir;
}

// An explicit source list, not watchEffect: the call awaits before touching anything else,
// so only what is read synchronously is tracked — and a field missing from that list makes
// the preview silently lag one change behind.
watch(
  () => [settings.protocol, settings.url, settings.region, settings.workspaceId, settings.model],
  async () => {
    endpoint.value = await invoke<string>("endpoint_url", { settings: toRaw(settings) });
  },
  { immediate: true }
);

const vendor = computed(() => PROTOCOLS[settings.protocol].vendor);
/** Region, workspace and the Model Studio links only mean something for Qwen. */
const isQwen = computed(() => vendor.value === "qwen");
/** The ASR model the server reported, for a custom endpoint only. */
const serverAsr = computed(() => visibleServerAsr(settings.url, settings.lastServerAsr));

/**
 * A relay that loads its own ASR may transcribe with another machine's worker. The dashboard
 * offers that switch; so does the app, with the options read from the relay itself. A node
 * whose worker is down stays in the list, greyed out with its reason — a gap would read as if
 * the machine were not part of the cluster at all.
 */
const relayTargets = ref<RelayAsrTarget[]>([]);
const relayChosen = ref("");
const relayLoaded = ref("");
const relayModel = ref("");
/** The endpoint answered /api/asr/config, so it picks the ASR model itself. */
const relayPresent = ref(false);
const relayLoading = ref(false);
const relayNodesUnknown = ref(false);
async function refreshRelayAsr() {
  // A built-in vendor has no custom URL and no such route; there is nothing to ask it.
  if (!settings.url) {
    relayTargets.value = [];
    relayPresent.value = false;
    relayLoading.value = false;
    relayNodesUnknown.value = false;
    return;
  }
  relayLoading.value = true;
  const found = await relayAsrConfig(settings.url, activeKey());
  relayLoading.value = false;
  relayPresent.value = found.ok;
  relayTargets.value = found.targets;
  relayLoaded.value = found.active;
  relayModel.value = found.model;
  relayNodesUnknown.value = found.nodesUnknown;
  if (!found.targets.some((o) => o.id === relayChosen.value)) relayChosen.value = "";
}
watch(() => settings.url, async () => await refreshRelayAsr(), { immediate: true });
const relayOptions = computed(() => relayTargets.value.map((o) => ({
  value: o.id,
  label: o.label,
  disabled: o.disabled,
  note: o.disabled ? t("relayAsrUnreachable") : undefined,
})));
const relayNote = computed(() => {
  const parts = [];
  if (relayModel.value) parts.push(relayModel.value);
  if (relayNodesUnknown.value) parts.push(t("relayAsrNodesUnknown"));
  return parts.length ? ` · ${parts.join(" · ")}` : "";
});
// The switch is relay-wide, so it is applied when picked, never at some later session start.
const relayPick = computed({
  get: () => relayChosen.value || relayLoaded.value,
  set: (v: string) => {
    if (v === (relayChosen.value || relayLoaded.value)) return;
    relayChosen.value = v;
    // The relay loads the new target in the background, so the row is refreshed once it answers.
    void (async () => { await relayAsrSelect(settings.url, activeKey(), v); await refreshRelayAsr(); })();
  },
});

const presets = computed(() =>
  PRESETS[settings.protocol].map((p) => ({ value: p.id, label: p.name, note: `${p.langs} ${t("langsUnit")}` }))
);
const CUSTOM = "\0custom";
const modelOptions = computed(() => [...presets.value, { value: CUSTOM, label: t("modelCustom") }]);
// Its own flag rather than "model is not a preset": typing a preset's name into the custom
// field must not snap the picker back and take the field away mid-edit.
const customModel = ref(!presets.value.some((p) => p.value === settings.model));
const modelPick = computed({
  get: () => (customModel.value ? CUSTOM : settings.model),
  set: (v: string) => {
    customModel.value = v === CUSTOM;
    if (v !== CUSTOM) settings.model = v;
  },
});

const apiKey = computed({ get: activeKey, set: setActiveKey });
/** Baidu's app key has no recognisable prefix, so it gets no example to imitate. */
const keyPlaceholder = computed(() => (vendor.value === "baidu" ? "" : "sk-..."));

/** The ASR model the protocol's payload names; "" where the API has none to choose. */
const asrDefault = computed(() => ASR_MODELS[settings.protocol]);
const asrOptions = computed(() =>
  asrDefault.value ? [{ value: asrDefault.value, label: asrDefault.value }, { value: CUSTOM, label: t("modelCustom") }] : []
);
// Derived, not remembered: the chosen id is persisted in settings and the flag is not, so a
// restarted app would hide the field behind a picker showing a value it never offers.
const customAsr = ref(!asrOptions.value.some((o) => o.value === (settings.asrModel || asrDefault.value)));
const asrPick = computed({
  get: () => (customAsr.value ? CUSTOM : settings.asrModel || asrDefault.value),
  set: (v: string) => {
    customAsr.value = v === CUSTOM;
    if (v !== CUSTOM) settings.asrModel = v === asrDefault.value ? "" : v;
  },
});

/**
 * A model belongs to one protocol and a URL to one vendor (the two Qwens share an endpoint),
 * so each is put away on the way out and brought back on return: a round trip through
 * another protocol no longer loses a custom model or proxy address.
 */
function pickProtocol(p: Protocol) {
  const from = settings.protocol;
  if (p === from) return;
  settings.savedModels[from] = settings.model;
  settings.savedUrls[PROTOCOLS[from].vendor] = settings.url;
  settings.protocol = p;
  settings.model = settings.savedModels[p] ?? PRESETS[p][0].id;
  settings.url = settings.savedUrls[PROTOCOLS[p].vendor] ?? "";
  customModel.value = !PRESETS[p].some((x) => x.id === settings.model);
  // An ASR model belongs to one protocol's payload, so the new one starts from its default.
  settings.asrModel = "";
  customAsr.value = false;
}

// A dropdown, not a segmented row: the list grows with every protocol added.
const protocolOptions = computed(() =>
  [
    { value: "qwen35", label: t("protocolQwen35"), note: t("vendorQwen") },
    { value: "qwen38", label: t("protocolQwen38"), note: t("vendorQwen") },
    { value: "openai", label: t("protocolOpenai") },
    { value: "gemini", label: t("protocolGemini"), note: "Google" },
    { value: "volc", label: t("protocolVolc"), note: t("vendorVolc") },
    { value: "baidu", label: t("protocolBaidu"), note: t("vendorBaidu") },
  ].map((o) => ({ ...o, icon: VENDOR_LOGO[o.value as Protocol].src, iconMono: VENDOR_LOGO[o.value as Protocol].mono }))
);
const protocolPick = computed({
  get: () => settings.protocol as string,
  set: (v: string) => pickProtocol(v as Protocol),
});

/** Model Studio console pages are per region; the region id is part of the path. */
const consoleUrl = (page: string) => `https://bailian.console.aliyun.com/${REGION_ID[settings.region]}/${page}`;
const keyConsole = computed(
  () =>
    ({
      qwen: consoleUrl("model/settings/api-key"),
      openai: "https://platform.openai.com/api-keys",
      gemini: "https://aistudio.google.com/apikey",
      volc: "https://console.volcengine.com/speech/new/setting/apikeys",
      // Baidu's old-console application list is where the AppID / API Key pair lives.
      baidu: "https://console.bce.baidu.com/ai-engine/old/#/ai/machinetranslation/app/list",
    })[vendor.value]
);
const KEY_LABEL = { qwen: "apiKeyGet", openai: "apiKeyGetOpenai", gemini: "apiKeyGetGemini", volc: "apiKeyGetVolc", baidu: "apiKeyGetBaidu" } as const;
/** Pages to switch something on by hand: Volcengine's model (and its free quota) before the key
 *  works, Model Studio's free quota (Beijing) before it applies. */
const ACTIVATE: Partial<Record<Vendor, { url: string; label: "volcActivate" | "baiduActivate" | "qwenFreeQuota" | "geminiFreeQuota" }>> = {
  baidu: { url: "https://console.bce.baidu.com/ai-engine/machinetranslation/overview/index?type=5", label: "baiduActivate" },
  gemini: { url: "https://aistudio.google.com/rate-limit", label: "geminiFreeQuota" },
  volc: { url: "https://console.volcengine.com/speech/new/setting/activate", label: "volcActivate" },
  qwen: { url: "https://bailian.console.aliyun.com/cn-beijing/costing-balance/free-quota?model=livetranslate", label: "qwenFreeQuota" },
};
// Singapore grants Model Studio's free quota automatically; only Beijing has a page to switch it on.
const activate = computed(() => (vendor.value === "qwen" && settings.region !== "beijing" ? undefined : ACTIVATE[vendor.value]));
const keyConsoleLabel = computed(() => t(KEY_LABEL[vendor.value]));
// The opener plugin, not an <a href>: a plain link navigates the app's own webview away.
const openUrl = (url: string) => invoke("plugin:opener|open_url", { url });

// A dropdown even with two entries: more regions will come once they carry the models.
const regionOptions = computed(() => [
  { value: "beijing", label: t("regionBJ") },
  { value: "singapore", label: t("regionSG") },
]);
const regionPick = computed({
  get: () => settings.region as string,
  set: (v: string) => (settings.region = v as Region),
});

/** Starts open when something in it is already set, so a configured override is never hidden. */
const advancedOpen = !!settings.url;
</script>

<template>
  <Sheet :title="t('settings')" @close="$emit('close')">
    <section class="group">
      <h3>{{ t("groupConn") }}</h3>

      <div class="field">
        <span class="label">{{ t("executionMode") }}</span>
        <Picker v-model="modePick" :options="modeOptions" :disabled="isRunning()" />
        <small v-if="settings.mode === 'local'">{{ t(settings.transcribeOnly ? "transcribeOnlyHint" : "localHint") }}</small>
        <small v-else-if="settings.transcribeOnly">{{ t("transcribeOnlyRemoteHint") }}</small>
        <small v-else-if="!localAllowed">{{ t("localUnsupported") }}</small>
      </div>

      <template v-if="settings.mode === 'local'">
        <div class="field">
          <span class="label">ASR</span>
          <Picker v-model="asrEnginePick" :options="asrEngineOptions" :disabled="isRunning()" />
        </div>
        <div class="field">
          <span class="label">{{ t("whisperModel") }}</span>
          <code class="endpoint">{{ settings.whisperModelPath || t("modelNotSelected") }}</code>
          <button class="link" :disabled="isRunning()" @click="chooseModel('whisper')">{{ t("chooseModel") }}</button>
        </div>
        <div class="field">
          <span class="label">SenseVoice</span>
          <code class="endpoint">{{ settings.sensevoiceModelPath || t("modelNotSelected") }}</code>
          <button class="link" :disabled="isRunning()" @click="chooseModel('sensevoice')">{{ t("chooseModel") }}</button>
        </div>
        <div v-if="!settings.transcribeOnly" class="field">
          <span class="label">{{ t("translationModel") }}</span>
          <code class="endpoint">{{ settings.translationModelPath || t("modelNotSelected") }}</code>
          <button class="link" :disabled="isRunning()" @click="chooseModel('translation')">{{ t("chooseModel") }}</button>
        </div>
        <div v-if="!settings.transcribeOnly" class="field">
          <span class="label">{{ t("translationPace") }}</span>
          <Picker v-model="pacePick" :options="paceOptions" :disabled="isRunning()" />
          <small>{{ t("paceHint") }}</small>
        </div>

        <div class="field">
          <span class="label">{{ t("speaker") }}</span>
          <button
            class="sw"
            :class="{ on: settings.speakerEnabled }"
            :disabled="isRunning()"
            @click="settings.speakerEnabled = !settings.speakerEnabled"
          />
          <small>{{ t("speakerHint") }}</small>
        </div>
        <template v-if="settings.speakerEnabled">
          <div class="field">
            <span class="label">{{ t("speakerEnv") }}</span>
            <Picker
              v-model="speakerEnvPick"
              :options="[
                { value: 'on-site', label: t('speakerEnvOnSite') },
                { value: 'online', label: t('speakerEnvOnline') },
              ]"
              :disabled="isRunning()"
            />
          </div>
          <div class="field">
            <span class="label">{{ t("speakerGranularity") }}</span>
            <Picker
              v-model="speakerGranPick"
              :options="[
                { value: 'vad', label: t('speakerGranularityVad') },
                { value: 'turn', label: t('speakerGranularityTurn') },
              ]"
              :disabled="isRunning()"
            />
          </div>
          <div class="field">
            <span class="label">{{ t("speakerThreshold") }}</span>
            <input
              v-model.number="settings.speakerThreshold"
              type="range"
              min="0.3"
              max="0.7"
              step="0.01"
              :disabled="isRunning()"
            />
            <small>{{ settings.speakerThreshold.toFixed(2) }}</small>
          </div>
          <div class="field">
            <span class="label">{{ t("speakerModel") }}</span>
            <code class="endpoint">{{ settings.speakerModelPath || t("speakerModelBuiltIn") }}</code>
            <button class="link" :disabled="isRunning()" @click="chooseSpeakerModel">{{ t("chooseModel") }}</button>
          </div>
        </template>
      </template>

      <template v-else>
      <div v-if="settings.mode === 'remote'" class="field">
        <span class="label">{{ t("protocol") }}</span>
        <Picker v-model="protocolPick" :options="protocolOptions" :disabled="isRunning()" />
        <small v-if="isQwen">{{ t("protocolHint") }}</small>
      </div>

      <label class="field">
        <span class="label">{{ t("apiKey") }}</span>
        <input v-model="apiKey" type="password" :placeholder="keyPlaceholder" spellcheck="false" />
        <small>
          {{ keyringOk ? t("apiKeyHint") : t("apiKeyPlain") }}
          <button class="link" @click.prevent="openUrl(keyConsole)">
            {{ keyConsoleLabel }} ↗
          </button>
          <button v-if="activate" class="link" @click.prevent="openUrl(activate.url)">
            {{ t(activate.label) }} ↗
          </button>
        </small>
      </label>
      </template>

      <!-- Baidu is the one vendor that needs a second credential: the AppID beside its key. -->
      <label v-if="vendor === 'baidu'" class="field">
        <span class="label">{{ t("appId") }}</span>
        <input v-model.trim="settings.baiduAppId" type="text" spellcheck="false" />
      </label>

      <div v-if="settings.mode === 'remote' && PROTOCOLS[settings.protocol].picksModel" class="field">
        <span class="label">{{ t("model") }}</span>
        <Picker v-model="modelPick" :options="modelOptions" :disabled="isRunning()" />
        <input
          v-if="customModel"
          v-model.trim="settings.model"
          type="text"
          :placeholder="t('modelCustomPh')"
          :disabled="isRunning()"
          spellcheck="false"
        />
        <!-- Regions carry different model lists; worth checking before blaming the app. -->
        <small v-if="isQwen">
          <button class="link" @click.prevent="openUrl(consoleUrl('model/market'))">{{ t("modelsLink") }} ↗</button>
        </small>
      </div>

      <!-- The ASR model the payload names. Only the JSON protocols with a transcription field
           can pick one; Qwen3.8 supplies its own, and Gemini and Volc transcribe inside the
           live model, so the row is absent there. A relay that loads its own ASR picks the
           model itself, so the row would be a choice that does nothing. -->
      <div v-if="settings.mode === 'remote' && asrDefault && !relayPresent && !relayLoading" class="field">
        <span class="label">{{ t("asrModel") }}</span>
        <Picker v-model="asrPick" :options="asrOptions" :disabled="isRunning()" />
        <input
          v-if="customAsr"
          v-model.trim="settings.asrModel"
          type="text"
          :placeholder="t('asrCustomPh')"
          :disabled="isRunning()"
          spellcheck="false"
        />
        <small>{{ t("asrHint") }}</small>
      </div>

      <!-- What the server is transcribing with. One model is loaded there and we cannot
           choose it, so it is shown, never set. -->
      <div v-if="settings.mode === 'remote' && serverAsr" class="field">
        <span class="label">{{ t("serverAsrModel") }}</span>
        <code class="endpoint">{{ serverAsr }}</code>
        <small>{{ t("serverAsrHint") }}</small>
      </div>

      <!-- Only a relay that answers /api/asr/config gets this row: the built-in vendors do
           not, and inventing a target for them would only be a way to fail. -->
      <div v-if="settings.mode === 'remote' && relayPresent" class="field">
        <span class="label">{{ t("relayAsr") }}</span>
        <Picker v-model="relayPick" :options="relayOptions" :disabled="isRunning()" />
        <small>{{ t("relayAsrHint") }}{{ relayNote }}</small>
      </div>

      <div v-if="settings.mode === 'remote' && isQwen" class="field">
        <span class="label">{{ t("region") }}</span>
        <Picker v-model="regionPick" :options="regionOptions" :disabled="isRunning()" />
      </div>

      <label v-if="settings.mode === 'remote' && isQwen" class="field">
        <span class="label">{{ t("workspace") }}</span>
        <!-- Beijing workspace IDs start with "llm-", every other region's with "ws-". -->
        <input
          v-model.trim="settings.workspaceId"
          type="text"
          :placeholder="settings.region === 'beijing' ? 'llm-xxxxxxxx' : 'ws-xxxxxxxx'"
          :disabled="isRunning()"
          spellcheck="false"
        />
        <small>
          {{ t("workspaceHint") }}
          <button class="link" @click.prevent="openUrl(consoleUrl('settings/workspace'))">{{ t("workspaceManage") }} ↗</button>
        </small>
      </label>
    </section>

    <!-- Hotwords are a field of Qwen's API only, so that group is Qwen's alone. The glossary is
         ours: local mode applies it after Whisper, and a remote protocol that cannot apply it is
         told so by the editor itself. It must stay visible in both. -->
    <section v-if="isQwen" class="group">
      <h3>{{ t("groupTranslate") }}</h3>
      <Hotwords />
    </section>

    <section class="group">
      <h3>{{ t("glossary") }}</h3>
      <GlossaryEditor :disabled="isRunning()" :mode="settings.mode" :protocol="settings.protocol" />
    </section>

    <!-- Native <details>: the open/closed state and keyboard handling come for free. -->
    <details v-if="settings.mode === 'remote'" class="group" :open="advancedOpen">
      <summary>{{ t("groupAdvanced") }}</summary>
      <div class="group-body">
        <label class="field">
          <span class="label">{{ t("url") }}</span>
          <input v-model.trim="settings.url" type="text" placeholder="wss://..." :disabled="isRunning()" spellcheck="false" />
          <small>{{ PROTOCOLS[settings.protocol].urlAsIs ? t("urlHintAsIs") : t("urlHint") }}</small>
        </label>

        <div class="field">
          <span class="label">{{ t("endpoint") }}</span>
          <code class="endpoint">{{ endpoint }}</code>
        </div>
      </div>
    </details>
  </Sheet>
</template>

<style scoped>
.group { display: flex; flex-direction: column; gap: 14px; }
.group + .group { padding-top: 16px; border-top: 1px solid var(--hairline); }
/* A step above the field labels, or the group titles read as just another field. */
.group > h3, .group > summary { margin: 0; font-size: 13px; font-weight: 700; color: var(--ink); }
summary { cursor: pointer; list-style-position: inside; }
/* <details> does not hand flex layout to its content, so the body spaces itself. */
.group-body { display: flex; flex-direction: column; gap: 14px; }

/* Label left, control right, everything else (custom-model input, hint) under the control —
   one row per setting instead of a label line plus a full-width control line. */
.field {
  display: grid;
  grid-template-columns: 96px minmax(0, 1fr);
  align-items: center;
  column-gap: 12px;
  row-gap: 6px;
}
.field > :not(.label) { grid-column: 2; }
.field small { font-size: 11.5px; line-height: 1.5; color: var(--ink-3); }

.endpoint {
  font-family: "SF Mono", "Cascadia Code", ui-monospace, monospace;
  font-size: 11.5px;
  line-height: 1.5;
  padding: 9px 11px;
  border-radius: var(--r-sm);
  background: var(--shade);
  color: var(--ink-2);
  word-break: break-all;
  user-select: text;
}

.link {
  padding: 0;
  font: inherit;
  color: var(--accent);
  text-decoration: underline;
  text-underline-offset: 2px;
}
.link:hover { filter: brightness(1.15); }

</style>
