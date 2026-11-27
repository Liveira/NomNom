<script lang="ts">
  import { onDestroy } from 'svelte';
  import Icon from '../../lib/icons/Icon.svelte';
  import ProgressBar from '../../lib/ui/ProgressBar.svelte';
  import Switch from '../../lib/ui/Switch.svelte';
  import {
    mobileIpc,
    onMobileMicDriverProgress,
    onMobileMicLevel,
    type MobileDevice,
    type MobileMicDriverProgress,
    type MobileMicLevelEvent,
    type MobileVirtualMicEndpoint,
    type MobileVirtualMicStatus,
  } from '../../lib/ipc';

  let {
    device,
    status = $bindable<MobileVirtualMicStatus | null>(null),
    onRefresh,
    onOpenPair,
    onNotice,
    onError,
  }: {
    device: MobileDevice | null;
    status: MobileVirtualMicStatus | null;
    onRefresh: () => void;
    onOpenPair: () => void;
    onNotice: (msg: string) => void;
    onError: (msg: string) => void;
  } = $props();

  const serial = $derived(device?.state === 'device' ? device.serial : null);
  const isWifi = $derived(device?.transport === 'wifi');

  let busy = $state(false);
  let refreshing = $state(false);
  let installing = $state(false);
  let driverProgress = $state<MobileMicDriverProgress | null>(null);

  let selectedDeviceId = $state('');
  let source = $state('mic');
  let gainPct = $state(100);
  let noiseGateDb = $state(-90);
  let muted = $state(false);
  let monitorEnabled = $state(false);

  let level = $state<MobileMicLevelEvent>({
    active: false,
    rms_db: -96,
    peak: 0,
    gated: false,
    clipping: false,
  });

  const endpoints = $derived(status?.endpoints ?? []);
  const virtualMicEndpoints = $derived(endpoints.filter((e) => e.kind === 'virtual_mic'));
  const otherVirtualEndpoints = $derived(endpoints.filter((e) => e.kind === 'virtual_other'));
  const speakerEndpoints = $derived(endpoints.filter((e) => e.kind === 'speaker'));
  const selectedEndpoint = $derived<MobileVirtualMicEndpoint | null>(
    endpoints.find((e) => e.id === selectedDeviceId) ??
      virtualMicEndpoints[0] ??
      otherVirtualEndpoints[0] ??
      null,
  );
  const isWindows = $derived((status?.platform ?? 'windows') === 'windows');
  const active = $derived(status?.active ?? false);
  const meterPct = $derived(
    active && !muted ? Math.max(0, Math.min(100, Math.round(((level.rms_db + 64) / 64) * 100))) : 0,
  );
  const peakPct = $derived(
    active && !muted ? Math.max(0, Math.min(100, Math.round(level.peak * 100))) : 0,
  );

  function syncFromStatus(st: MobileVirtualMicStatus) {
    status = st;
    if (st.device_id && (!selectedDeviceId || st.active || !st.endpoints.some((e) => e.id === selectedDeviceId))) {
      selectedDeviceId = st.device_id;
    } else if (!selectedDeviceId && st.endpoints.length > 0) {
      const first =
        st.endpoints.find((e) => e.kind === 'virtual_mic') ??
        st.endpoints.find((e) => e.kind === 'virtual_other');
      if (first) selectedDeviceId = first.id;
    }
    source = st.source || 'mic';
    gainPct = st.gain_pct;
    noiseGateDb = st.noise_gate_db;
    muted = st.muted;
    monitorEnabled = st.monitor_enabled;
  }

  async function loadStatus() {
    refreshing = true;
    try {
      const st = await mobileIpc.micStatus();
      syncFromStatus(st);
    } catch (e) {
      onError(String(e));
    } finally {
      refreshing = false;
    }
  }

  void loadStatus();

  let unsubs: (() => void)[] = [];
  let gone = false;
  const track = (p: Promise<() => void>) =>
    void p
      .then((u) => {
        if (gone) u();
        else unsubs.push(u);
      })
      .catch(() => {});

  track(
    onMobileMicLevel((ev) => {
      level = ev;
      if (!ev.active && status?.active) {
        void loadStatus();
      }
    }),
  );
  track(
    onMobileMicDriverProgress((p) => {
      driverProgress = p;
    }),
  );

  onDestroy(() => {
    gone = true;
    unsubs.forEach((u) => u());
  });

  async function startOrRestart() {
    if (!serial) return;
    busy = true;
    try {
      const ep = endpoints.find((e) => e.id === selectedDeviceId) ?? null;
      const st = await mobileIpc.micStart(serial, {
        deviceId: selectedDeviceId || undefined,
        source,
        gainPct,
        noiseGateDb,
        muted,
        monitorEnabled,
        allowSpeakerFallback: ep?.kind === 'speaker',
      });
      syncFromStatus(st);
      const micLabel = st.mic_name || st.device_name || 'virtual microphone';
      onNotice(`Phone microphone active → pick "${micLabel}" in Discord, OBS or Zoom`);
      onRefresh();
    } catch (e) {
      onError(String(e));
    } finally {
      busy = false;
    }
  }

  async function stopMic() {
    busy = true;
    try {
      const st = await mobileIpc.micStop();
      syncFromStatus(st);
      level = { active: false, rms_db: -96, peak: 0, gated: false, clipping: false };
      onNotice('Virtual microphone stopped');
      onRefresh();
    } catch (e) {
      onError(String(e));
    } finally {
      busy = false;
    }
  }

  async function tuneLive(patch: {
    muted?: boolean;
    gainPct?: number;
    noiseGateDb?: number;
    monitorEnabled?: boolean;
  }) {
    if (patch.muted !== undefined) muted = patch.muted;
    if (patch.gainPct !== undefined) gainPct = patch.gainPct;
    if (patch.noiseGateDb !== undefined) noiseGateDb = patch.noiseGateDb;
    if (patch.monitorEnabled !== undefined) monitorEnabled = patch.monitorEnabled;
    try {
      const st = await mobileIpc.micTune(patch);
      status = st;
    } catch {
      /* ignore transient tune errors */
    }
  }

  async function installVirtualDriver() {
    installing = true;
    driverProgress = { stage: 'Preparing VB-Audio Virtual Cable installer…', done: 0, total: null };
    try {
      const msg = await mobileIpc.micInstallDriver();
      onNotice(msg);
      await loadStatus();
    } catch (e) {
      onError(String(e));
    } finally {
      installing = false;
      driverProgress = null;
    }
  }

  async function openSoundPanel() {
    try {
      await mobileIpc.micOpenSound();
    } catch (e) {
      onError(String(e));
    }
  }
</script>

<div class="mic-layout">
  <!-- Left Column: Live Virtual Microphone Console -->
  <section class="panel-box">
    <div class="bar">
      <div>
        <div class="title-row">
          <h3>Virtual Mic Studio</h3>
          {#if active}
            <span class="pill live"><Icon name="mic" size={12} /> Live</span>
          {:else if status?.has_virtual_driver}
            <span class="pill ok"><Icon name="check" size={12} /> Driver ready</span>
          {:else if isWindows}
            <span class="pill warn"><Icon name="warn" size={12} /> Driver needed</span>
          {/if}
          {#if serial}
            <span class="pill">
              <Icon name={isWifi ? 'wifi' : 'usb'} size={12} />
              {isWifi ? 'Wi-Fi' : 'USB'}
            </span>
          {/if}
        </div>
        <p class="sub">
          Routes your phone microphone straight into a virtual microphone driver without changing your PC speakers or headphones (Android 11+).
        </p>
      </div>

      <div class="bar-acts">
        {#if !serial}
          <button class="primary" onclick={onOpenPair}>
            <Icon name="wifi" size={14} /> Pair phone
          </button>
        {/if}
        <button class="plain" disabled={refreshing} onclick={() => void loadStatus()}>
          <Icon name="refresh" size={14} /> Refresh
        </button>
        {#if active}
          <button class="plain danger-btn" disabled={busy} onclick={stopMic}>
            <Icon name="square" size={13} /> Stop
          </button>
          <button class="primary" disabled={!serial || busy} onclick={startOrRestart}>
            <Icon name="mic" size={14} /> Apply &amp; Restart
          </button>
        {:else}
          <button
            class="primary"
            disabled={!serial || busy || (!status?.has_virtual_driver && !selectedDeviceId)}
            onclick={startOrRestart}
          >
            <Icon name="mic" size={14} /> Start Virtual Mic
          </button>
        {/if}
      </div>
    </div>

    <!-- Live Routing Path Summary -->
    <div class="route-strip" class:ready={selectedEndpoint?.kind === 'virtual_mic'}>
      <div class="route-node">
        <span class="r-lbl">Source</span>
        <strong translate="no">{device?.model || 'Android Phone'}</strong>
      </div>
      <Icon name="arrow" size={15} />
      <div class="route-node">
        <span class="r-lbl">Driver Input</span>
        <strong translate="no">{selectedEndpoint?.name || 'No virtual driver selected'}</strong>
      </div>
      <Icon name="arrow" size={15} />
      <div class="route-node target">
        <span class="r-lbl">Select in Discord / OBS / Zoom</span>
        <strong translate="no">
          {#if selectedEndpoint?.mic_name}
            {selectedEndpoint.mic_name}
          {:else if selectedEndpoint?.kind === 'speaker'}
            Preview only (not a virtual mic)
          {:else}
            Install VB-Cable to expose a virtual mic
          {/if}
        </strong>
      </div>
    </div>

    <!-- Live VU Meter + Instant Mute -->
    <div class="vu-card">
      <div class="vu-top">
        <div class="vu-left">
          <span class="vu-title">Live Input Level</span>
          <span class="vu-db tabular">
            {#if !active}
              Idle
            {:else if muted}
              Muted
            {:else}
              {Math.round(level.rms_db)} dB
            {/if}
          </span>
          {#if active && level.gated && !muted}
            <span class="pill">Gate active</span>
          {/if}
          {#if active && level.clipping && !muted}
            <span class="pill warn">Limiter</span>
          {/if}
        </div>
        <button
          class="plain sm"
          class:danger-btn={muted}
          onclick={() => void tuneLive({ muted: !muted })}
        >
          <Icon name="mic" size={13} />
          {muted ? 'Unmute' : 'Mute'}
        </button>
      </div>
      <div class="vu-track" role="meter" aria-label="Phone microphone level" aria-valuemin={0} aria-valuemax={100} aria-valuenow={meterPct}>
        <div class="vu-fill" class:hot={meterPct > 84} style:width="{meterPct}%"></div>
        {#if peakPct > 2}
          <div class="vu-peak" style:left="{peakPct}%"></div>
        {/if}
      </div>
    </div>

    {#if status?.last_error}
      <div class="err-note" role="status">{status.last_error}</div>
    {/if}

    <!-- Driver & Capture Profile Selectors -->
    <div class="form-grid">
      <label>
        <span>Virtual microphone driver</span>
        <select bind:value={selectedDeviceId}>
          {#if virtualMicEndpoints.length === 0 && otherVirtualEndpoints.length === 0}
            <option value="">No virtual mic driver installed</option>
          {/if}
          {#if virtualMicEndpoints.length > 0}
            <optgroup label="Virtual Microphone Drivers (Recommended)">
              {#each virtualMicEndpoints as ep (ep.id)}
                <option value={ep.id} translate="no">
                  {ep.name}{ep.mic_name ? ` → ${ep.mic_name}` : ''}
                </option>
              {/each}
            </optgroup>
          {/if}
          {#if otherVirtualEndpoints.length > 0}
            <optgroup label="Other Virtual Devices">
              {#each otherVirtualEndpoints as ep (ep.id)}
                <option value={ep.id} translate="no">{ep.name}</option>
              {/each}
            </optgroup>
          {/if}
          {#if speakerEndpoints.length > 0}
            <optgroup label="Speakers / Headphones (Preview only)">
              {#each speakerEndpoints as ep (ep.id)}
                <option value={ep.id} translate="no">{ep.name}</option>
              {/each}
            </optgroup>
          {/if}
        </select>
      </label>

      <label>
        <span>Phone microphone profile</span>
        <select
          bind:value={source}
          onchange={() => {
            if (active && serial && !busy) void startOrRestart();
          }}
        >
          <option value="mic">Natural Mic (Recommended — Clear &amp; Full Range)</option>
          <option value="mic-camcorder">Far-Field / Desk (Camcorder — Max Sensitivity)</option>
          <option value="mic-voice-recognition">Clean Speech (Voice Recognition)</option>
          <option value="mic-voice-communication">Close-Talk Phone Call (Heavy Noise Filter)</option>
          <option value="mic-unprocessed">Studio Raw (Unprocessed Low Gain)</option>
        </select>
      </label>
    </div>

    <!-- Real-time DSP Controls (apply immediately while live) -->
    <div class="sliders">
      <div class="slider-block">
        <div class="sl-head">
          <span>Microphone gain / boost</span>
          <strong class="tabular">{gainPct}%</strong>
        </div>
        <input
          type="range"
          min="0"
          max="300"
          step="5"
          value={gainPct}
          oninput={(e) => void tuneLive({ gainPct: Number((e.currentTarget as HTMLInputElement).value) })}
        />
      </div>

      <div class="slider-block">
        <div class="sl-head">
          <span>Noise gate (cuts background hiss &amp; keyboard noise)</span>
          <strong class="tabular">{noiseGateDb <= -88 ? 'Off' : `${noiseGateDb} dB`}</strong>
        </div>
        <input
          type="range"
          min="-90"
          max="-20"
          step="2"
          value={noiseGateDb}
          oninput={(e) => void tuneLive({ noiseGateDb: Number((e.currentTarget as HTMLInputElement).value) })}
        />
      </div>
    </div>

    <div class="toggles-grid">
      <div class="tg-item">
        <div>
          <strong>Mute microphone</strong>
          <p class="sub">Silences the virtual mic immediately without disconnecting.</p>
        </div>
        <Switch checked={muted} label="Mute microphone" onchange={(v) => void tuneLive({ muted: v })} />
      </div>

      <div class="tg-item">
        <div>
          <strong>Monitor in headphones</strong>
          <p class="sub">Hear your own phone mic locally to test sound quality.</p>
        </div>
        <Switch
          checked={monitorEnabled}
          label="Monitor in headphones"
          onchange={(v) => void tuneLive({ monitorEnabled: v })}
        />
      </div>
    </div>
  </section>

  <!-- Right Column: Virtual Driver Setup & Active Windows Microphones -->
  <div class="mic-side">
    <section class="panel-box">
      <h3>Virtual Microphone Driver</h3>

      {#if !isWindows}
        <div class="bridge-card">
          <div class="bhead">
            <strong>Native PipeWire / PulseAudio Virtual Mic</strong>
            <span class="pill ok">Built-in</span>
          </div>
          <p class="sub">
            NomNom creates a native <code>NomNom Phone Mic</code> input automatically when you start streaming — no extra driver required.
          </p>
          <ol class="mini-steps">
            <li>Click <strong>Start Virtual Mic</strong>.</li>
            <li>Select <strong>NomNom Phone Mic</strong> in Discord, OBS, Zoom or browser calls.</li>
          </ol>
          <button class="plain" onclick={openSoundPanel}>
            <Icon name="sliders" size={14} /> Open Sound Settings
          </button>
        </div>
      {:else}
        {#if !status?.has_virtual_driver}
          <div class="bridge-card highlight">
            <div class="bhead">
              <strong>Install VB-Audio Virtual Cable (Free)</strong>
              <span class="pill warn">Required on Windows</span>
            </div>
            <p class="sub">
              Windows requires a Microsoft-signed kernel audio driver so Discord, OBS, Zoom and games can pick up your phone as a real microphone. VB-Cable is free, lightweight and runs with zero background bloat.
            </p>
            {#if installing && driverProgress}
              <div class="prog-box">
                <span class="sub">{driverProgress.stage}</span>
                <ProgressBar
                  value={driverProgress.total ? driverProgress.done / driverProgress.total : null}
                  label="Downloading VB-Cable driver"
                />
              </div>
            {/if}
            <div class="card-acts">
              <button class="primary" disabled={installing} onclick={installVirtualDriver}>
                <Icon name="cloud-download" size={14} />
                {installing ? 'Installing VB-Cable…' : 'Install VB-Cable Driver'}
              </button>
              <a class="plain link-a" href="https://vb-audio.com/Cable/" target="_blank" rel="noreferrer">
                <Icon name="external" size={13} /> vb-audio.com
              </a>
            </div>
          </div>
        {:else}
          <div class="bridge-card">
            <div class="bhead">
              <strong>Virtual Mic Driver Ready</strong>
              <span class="pill ok">Detected</span>
            </div>
            <ol class="mini-steps">
              <li>Click <strong>Start Virtual Mic</strong> on the left. Your normal speakers and headphones stay untouched.</li>
              <li>Open Discord, OBS, Zoom, Meet or your game audio settings.</li>
              <li>
                Choose <strong translate="no">{selectedEndpoint?.mic_name || 'CABLE Output (VB-Audio Virtual Cable)'}</strong> as your input microphone.
              </li>
            </ol>
            <div class="card-acts">
              <button class="plain" onclick={openSoundPanel}>
                <Icon name="sliders" size={14} /> Windows Recording Devices
              </button>
              <button class="plain" disabled={installing} onclick={installVirtualDriver}>
                <Icon name="cloud-download" size={13} /> Install / Repair VB-Cable
              </button>
            </div>
          </div>
        {/if}

        <div class="bridge-card">
          <div class="bhead">
            <strong>Detected Windows Microphones</strong>
            <span class="pill tabular">{status?.capture_mics.length ?? 0}</span>
          </div>
          {#if (status?.capture_mics.length ?? 0) === 0}
            <p class="sub">No active recording devices detected yet.</p>
          {:else}
            <ul class="cap-list">
              {#each status?.capture_mics ?? [] as mic (mic)}
                <li class:matched={selectedEndpoint?.mic_name === mic}>
                  <Icon name="mic" size={12} />
                  <span translate="no">{mic}</span>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}
    </section>
  </div>
</div>

<style>
  .mic-layout {
    display: grid;
    grid-template-columns: minmax(0, 1.45fr) minmax(290px, 0.95fr);
    gap: 14px;
    align-items: start;
  }
  @media (max-width: 940px) {
    .mic-layout {
      grid-template-columns: 1fr;
    }
  }
  .mic-side {
    display: grid;
    gap: 14px;
  }
  .panel-box {
    background: var(--surface-1);
    border: 1px solid var(--border);
    border-radius: var(--radius-l);
    padding: 18px 20px;
    box-shadow: var(--shadow-card);
    display: grid;
    gap: 14px;
    align-content: start;
  }
  .bar {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }
  .title-row {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .bar-acts {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  h3 {
    margin: 0;
    font-size: 15px;
  }
  .sub {
    margin: 2px 0 0;
    font-size: 12.5px;
    color: var(--text-3);
    line-height: 1.45;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 8px;
    border-radius: var(--radius-xs);
    background: var(--surface-3);
    color: var(--text-2);
    font-size: 11px;
    font-weight: 600;
  }
  .pill.ok {
    background: var(--glow-mint);
    color: var(--ok);
  }
  .pill.live {
    background: var(--glow-peach);
    color: var(--accent-text);
  }
  .pill.warn {
    background: var(--glow-blush);
    color: var(--danger);
  }

  .route-strip {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
    padding: 11px 13px;
    border-radius: var(--radius-m);
    background: var(--surface-2);
    border: 1px solid var(--border);
    color: var(--text-3);
  }
  .route-strip.ready {
    border-color: var(--border-glow);
  }
  .route-node {
    display: grid;
    gap: 2px;
    min-width: 120px;
    flex: 1 1 130px;
  }
  .r-lbl {
    font-size: 10.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-3);
  }
  .route-node strong {
    font-size: 12.5px;
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .route-node.target strong {
    color: var(--accent-text);
  }

  .vu-card {
    display: grid;
    gap: 8px;
    padding: 12px 14px;
    border-radius: var(--radius-m);
    background: var(--surface-2);
    border: 1px solid var(--border);
  }
  .vu-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .vu-left {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .vu-title {
    font-size: 12.5px;
    font-weight: 700;
    color: var(--text);
  }
  .vu-db {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-2);
  }
  .vu-track {
    position: relative;
    height: 10px;
    border-radius: var(--radius-pill);
    background: var(--surface-1);
    border: 1px solid var(--border);
    overflow: hidden;
  }
  .vu-fill {
    height: 100%;
    border-radius: var(--radius-pill);
    background: var(--ok);
    transition: width 60ms linear;
  }
  .vu-fill.hot {
    background: var(--danger);
  }
  .vu-peak {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--accent);
    transform: translateX(-1px);
  }

  .err-note {
    padding: 9px 12px;
    border-radius: var(--radius-s);
    background: var(--glow-blush);
    border: 1px solid color-mix(in srgb, var(--danger) 35%, transparent);
    color: var(--danger);
    font-size: 12.5px;
  }

  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 10px;
  }
  label {
    display: grid;
    gap: 4px;
    font-size: 12px;
    color: var(--text-3);
    font-weight: 600;
  }
  select {
    padding: 7px 10px;
    border-radius: var(--radius-s);
    border: 1px solid var(--border-strong);
    background: var(--surface-2);
    color: var(--text);
    font-size: 13px;
  }

  .sliders {
    display: grid;
    gap: 12px;
  }
  .slider-block {
    display: grid;
    gap: 5px;
  }
  .sl-head {
    display: flex;
    justify-content: space-between;
    font-size: 12.5px;
    color: var(--text-2);
  }
  input[type='range'] {
    width: 100%;
    accent-color: var(--accent);
  }

  .toggles-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 10px;
  }
  .tg-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 12px;
    border-radius: var(--radius-s);
    background: var(--surface-2);
    border: 1px solid var(--border);
    font-size: 12.5px;
  }

  .bridge-card {
    display: grid;
    gap: 9px;
    padding: 12px 14px;
    border-radius: var(--radius-m);
    background: var(--surface-2);
    border: 1px solid var(--border);
  }
  .bridge-card.highlight {
    border-color: var(--border-glow);
  }
  .bhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 13px;
  }
  .mini-steps {
    margin: 0;
    padding-left: 18px;
    display: grid;
    gap: 4px;
    font-size: 12.5px;
    color: var(--text-2);
    line-height: 1.45;
  }
  .prog-box {
    display: grid;
    gap: 6px;
  }
  .card-acts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .cap-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 5px;
  }
  .cap-list li {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 9px;
    border-radius: var(--radius-xs);
    background: var(--surface-1);
    border: 1px solid var(--border);
    font-size: 12px;
    color: var(--text-2);
  }
  .cap-list li.matched {
    border-color: var(--border-glow);
    color: var(--accent-text);
    font-weight: 600;
  }

  .plain,
  .primary {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 7px 13px;
    border-radius: var(--radius-s);
    border: 1px solid var(--border-strong);
    background: var(--surface-2);
    color: inherit;
    font-weight: 600;
    font-size: 12.5px;
    cursor: pointer;
    text-decoration: none;
  }
  .plain.sm {
    padding: 4px 9px;
    font-size: 12px;
  }
  .plain:hover:not(:disabled) {
    background: var(--surface-3);
  }
  .primary {
    background: var(--accent);
    color: var(--on-accent);
    border-color: transparent;
  }
  .primary:hover:not(:disabled) {
    background: var(--accent-hover);
  }
  .danger-btn {
    color: var(--danger);
  }
  button:disabled {
    opacity: 0.45;
    cursor: default;
  }
</style>
