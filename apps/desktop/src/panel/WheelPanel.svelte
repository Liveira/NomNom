<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Icon from '../lib/icons/Icon.svelte';
  import { i18n } from '../lib/i18n/index.svelte';
  import { wheelIpc, type WheelPayload } from '../lib/ipc';
  import { layoutWheelSlots, WHEEL_METRICS, type WheelSlot } from './wheelGeometry';

  let payload = $state<WheelPayload | null>(null);
  let hoveredId = $state<string | null>(null);
  let running = $state(false);

  const slots = $derived<WheelSlot[]>(payload ? layoutWheelSlots(payload.items, WHEEL_METRICS) : []);
  const activeSlot = $derived<WheelSlot | null>(slots.find((s) => s.item.id === hoveredId) ?? null);
  const topSuggested = $derived<WheelSlot | null>(
    slots.find((s) => s.hotkey === 1) ?? null,
  );
  const hasSuggestions = $derived((payload?.summary.highlighted_count ?? 0) > 0);

  function trigger(actionId: string) {
    if (running) return;
    running = true;
    void wheelIpc.run(actionId);
  }

  function close() {
    if (running) return;
    running = true;
    void wheelIpc.close();
  }

  function hubAction() {
    if (activeSlot) {
      trigger(activeSlot.item.id);
    } else if (topSuggested) {
      trigger(topSuggested.item.id);
    } else {
      trigger('launcher');
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      close();
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      hubAction();
      return;
    }
    if (e.key === ' ' || e.key.toLowerCase() === 'k') {
      e.preventDefault();
      trigger('launcher');
      return;
    }
    if (e.key.toLowerCase() === 'o') {
      e.preventDefault();
      trigger('open_app');
      return;
    }
    if (/^[1-9]$/.test(e.key)) {
      const num = Number(e.key);
      const match = slots.find((s) => s.hotkey === num);
      if (match) {
        e.preventDefault();
        trigger(match.item.id);
      }
      return;
    }
    if (e.key === 'Tab' || e.key === 'ArrowRight' || e.key === 'ArrowDown' || e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
      if (slots.length === 0) return;
      e.preventDefault();
      const forward = e.key === 'ArrowRight' || e.key === 'ArrowDown' || (e.key === 'Tab' && !e.shiftKey);
      const cur = slots.findIndex((s) => s.item.id === hoveredId);
      const next = cur < 0
        ? (forward ? 0 : slots.length - 1)
        : (cur + (forward ? 1 : slots.length - 1)) % slots.length;
      hoveredId = slots[next].item.id;
    }
  }

  function onBackdropClick(e: MouseEvent) {
    if (e.target === e.currentTarget) {
      close();
    }
  }

  function summaryIcon(kind: string): string {
    switch (kind) {
      case 'recording': return 'record';
      case 'archive_files': return 'package';
      case 'selected_files':
      case 'clipboard_files': return 'file';
      case 'selected_folders': return 'folder';
      case 'media_url': return 'download';
      case 'tracking_url':
      case 'web_url': return 'link';
      case 'json_text': return 'wrench';
      case 'color_text': return 'palette';
      case 'selected_text':
      case 'clipboard_text': return 'file-text';
      case 'clipboard_image': return 'image';
      case 'pinned_window': return 'pin';
      default: return 'sparkle';
    }
  }

  onMount(() => {
    void wheelIpc.context().then(async (ctx) => {
      payload = ctx;
      await tick();
      await wheelIpc.ready();
    });
  });
</script>

<svelte:window onkeydown={onKey} />

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="shell" onclick={onBackdropClick}>
  {#if payload}
    <div class="wheel-stage" style={`width:${WHEEL_METRICS.size}px;height:${WHEEL_METRICS.size}px`}>
      <svg
        class="wheel-svg"
        width={WHEEL_METRICS.size}
        height={WHEEL_METRICS.size}
        viewBox={`0 0 ${WHEEL_METRICS.size} ${WHEEL_METRICS.size}`}
        role="menu"
        aria-label={i18n.t('NomNom tool wheel')}
      >
        <!-- Subtle architectural ring guides -->
        <circle
          class="ring-guide"
          cx={WHEEL_METRICS.cx}
          cy={WHEEL_METRICS.cy}
          r={WHEEL_METRICS.outerMaxR + 3}
        />
        <circle
          class="ring-guide inner"
          cx={WHEEL_METRICS.cx}
          cy={WHEEL_METRICS.cy}
          r={(WHEEL_METRICS.innerMaxR + WHEEL_METRICS.outerMinR) / 2}
        />

        {#each slots as slot (slot.item.id)}
          {@const hovered = hoveredId === slot.item.id}
          <g
            class="slice"
            class:inner={slot.item.ring === 'inner'}
            class:outer={slot.item.ring === 'outer'}
            class:highlighted={slot.item.highlighted}
            class:strong={slot.item.priority >= 2}
            class:urgent={slot.item.urgent}
            class:muted={hasSuggestions && !slot.item.highlighted && !hovered}
            class:hovered
            role="menuitem"
            tabindex="-1"
            aria-label={i18n.t(slot.item.label)}
            onpointerenter={() => (hoveredId = slot.item.id)}
            onpointerleave={() => { if (hoveredId === slot.item.id) hoveredId = null; }}
            onclick={(e) => { e.stopPropagation(); trigger(slot.item.id); }}
          >
            <path class="wedge" d={slot.path} />
            {#if slot.item.highlighted || hovered}
              <path class="rim" d={slot.accentArc} />
            {/if}
          </g>
        {/each}
      </svg>

      <!-- Crisp HTML label & icon layer pinned to exact SVG wedge centroids -->
      <div class="labels-layer" aria-hidden="true">
        {#each slots as slot (slot.item.id)}
          {@const hovered = hoveredId === slot.item.id}
          <div
            class="slot-face"
            class:inner={slot.item.ring === 'inner'}
            class:outer={slot.item.ring === 'outer'}
            class:highlighted={slot.item.highlighted}
            class:strong={slot.item.priority >= 2}
            class:urgent={slot.item.urgent}
            class:muted={hasSuggestions && !slot.item.highlighted && !hovered}
            class:hovered
            style={`left:${slot.cx}px;top:${slot.cy}px`}
          >
            <span class="slot-icon">
              <Icon name={slot.item.icon} size={slot.item.ring === 'inner' ? 19 : 16} stroke={2} />
            </span>
            <span class="slot-label">{i18n.t(slot.item.label)}</span>
          </div>
          {#if slot.hotkey !== null}
            <span
              class="hotkey-pip"
              class:urgent={slot.item.urgent}
              class:hovered
              style={`left:${slot.badgeX}px;top:${slot.badgeY}px`}
            >
              {slot.hotkey}
            </span>
          {/if}
        {/each}
      </div>

      <!-- Center Context & Live Preview Hub -->
      <button
        type="button"
        class="hub"
        class:has-context={hasSuggestions}
        class:urgent={payload.summary.kind === 'recording'}
        style={`width:${WHEEL_METRICS.hubRadius * 2}px;height:${WHEEL_METRICS.hubRadius * 2}px`}
        onclick={(e) => { e.stopPropagation(); hubAction(); }}
      >
        {#if activeSlot}
          <span class="hub-ico" class:urgent={activeSlot.item.urgent} class:highlighted={activeSlot.item.highlighted}>
            <Icon name={activeSlot.item.icon} size={20} stroke={2.1} />
          </span>
          <strong class="hub-title">{i18n.t(activeSlot.item.label)}</strong>
          {#if activeSlot.item.reason}
            <span class="hub-reason" class:urgent={activeSlot.item.urgent}>{i18n.t(activeSlot.item.reason)}</span>
          {:else}
            <span class="hub-desc">{i18n.t(activeSlot.item.description)}</span>
          {/if}
          {#if activeSlot.item.shortcut}
            <kbd class="hub-kbd" translate="no">{activeSlot.item.shortcut}</kbd>
          {/if}
        {:else}
          <span class="hub-ico" class:urgent={payload.summary.kind === 'recording'} class:highlighted={hasSuggestions}>
            <Icon name={summaryIcon(payload.summary.kind)} size={19} stroke={2} />
          </span>
          <strong class="hub-title">{i18n.t(payload.summary.label)}</strong>
          {#if payload.summary.detail}
            <span class="hub-detail" translate="no">{payload.summary.detail}</span>
          {/if}
          {#if topSuggested}
            <span class="hub-hint">
              {i18n.t('Enter')}: {i18n.t(topSuggested.item.label)}
            </span>
          {:else}
            <kbd class="hub-kbd" translate="no">{payload.wheel_shortcut}</kbd>
          {/if}
        {/if}
      </button>
    </div>

    <!-- Compact bottom quick bar -->
    <div class="bar" onclick={(e) => e.stopPropagation()}>
      <div class="ctx-pill" title={payload.summary.detail || payload.summary.app_name}>
        <span class="dot" class:active={hasSuggestions} class:urgent={payload.summary.kind === 'recording'}></span>
        <span class="ctx-label">{i18n.t(payload.summary.label)}</span>
        {#if payload.summary.app_name && payload.summary.detail !== payload.summary.app_name}
          <span class="sep">·</span>
          <span class="ctx-app" translate="no">{payload.summary.app_name}</span>
        {/if}
      </div>

      <div class="bar-actions">
        <button type="button" class="bar-btn" onclick={() => trigger('launcher')}>
          <Icon name="search" size={14} />
          <span>{i18n.t('Search')}</span>
          {#if payload.launcher_shortcut}
            <kbd translate="no">{payload.launcher_shortcut}</kbd>
          {/if}
        </button>
        <button type="button" class="bar-btn" onclick={() => trigger('open_app')}>
          <Icon name="home" size={14} />
          <span>NomNom</span>
        </button>
        <button type="button" class="bar-btn close" aria-label={i18n.t('Close')} onclick={close}>
          <kbd translate="no">Esc</kbd>
        </button>
      </div>
    </div>
  {/if}
</div>

<style>
  :global(html),
  :global(body) {
    background: transparent !important;
    overflow: hidden;
    user-select: none;
    -webkit-user-select: none;
  }

  .shell {
    width: 100vw;
    height: 100vh;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-start;
    padding-top: 0;
    animation: wheel-in 130ms var(--ease-out);
  }

  @keyframes wheel-in {
    from {
      opacity: 0;
      transform: scale(0.93);
    }
    to {
      opacity: 1;
      transform: scale(1);
    }
  }

  :global(html[data-opaque]) .shell {
    background: radial-gradient(
      circle at 50% 45%,
      color-mix(in srgb, var(--accent) 8%, var(--bg)) 0%,
      var(--bg) 72%
    );
    border: 1px solid var(--border-strong);
    box-sizing: border-box;
    animation: none;
  }

  :global(html[data-opaque]) .wheel-stage {
    filter: none;
  }

  @media (prefers-reduced-motion: reduce) {
    .shell {
      animation: none;
    }
  }

  .wheel-stage {
    position: relative;
    flex: none;
    filter: drop-shadow(0 12px 26px rgba(0, 0, 0, 0.38));
  }

  .wheel-svg {
    display: block;
    overflow: visible;
  }

  .ring-guide {
    fill: none;
    stroke: color-mix(in srgb, var(--border-strong) 45%, transparent);
    stroke-width: 1;
    pointer-events: none;
  }

  .ring-guide.inner {
    stroke-dasharray: 3 5;
    opacity: 0.55;
  }

  .slice {
    cursor: pointer;
    outline: none;
  }

  .slice .wedge {
    fill: color-mix(in srgb, var(--surface-1) 94%, transparent);
    stroke: var(--border-strong);
    stroke-width: 1.1;
    transition: fill 110ms ease, stroke 110ms ease, opacity 110ms ease;
  }

  .slice.outer .wedge {
    fill: color-mix(in srgb, var(--surface-2) 93%, transparent);
  }

  .slice.muted .wedge {
    opacity: 0.78;
  }

  .slice.highlighted .wedge {
    fill: color-mix(in srgb, var(--accent) 14%, var(--surface-1));
    stroke: color-mix(in srgb, var(--accent) 72%, var(--border-strong));
    stroke-width: 1.5;
  }

  .slice.highlighted.strong .wedge {
    fill: color-mix(in srgb, var(--accent) 22%, var(--surface-1));
    stroke: var(--accent);
    stroke-width: 1.7;
  }

  .slice.urgent .wedge {
    fill: color-mix(in srgb, var(--danger) 24%, var(--surface-1));
    stroke: var(--danger);
    stroke-width: 1.8;
  }

  .slice.hovered .wedge {
    fill: color-mix(in srgb, var(--accent) 32%, var(--surface-2));
    stroke: var(--accent);
    stroke-width: 2;
    opacity: 1;
  }

  .slice.urgent.hovered .wedge {
    fill: color-mix(in srgb, var(--danger) 36%, var(--surface-2));
    stroke: var(--danger);
  }

  .slice .rim {
    fill: none;
    stroke: var(--accent);
    stroke-width: 3.2;
    stroke-linecap: butt;
    pointer-events: none;
    opacity: 0.92;
  }

  .slice.urgent .rim {
    stroke: var(--danger);
  }

  .labels-layer {
    position: absolute;
    inset: 0;
    pointer-events: none;
  }

  .slot-face {
    position: absolute;
    transform: translate(-50%, -50%);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 3px;
    text-align: center;
    color: var(--text-2);
    width: 78px;
    transition: color 100ms ease, opacity 100ms ease, transform 100ms ease;
  }

  .slot-face.inner {
    width: 82px;
    gap: 4px;
  }

  .slot-face.muted {
    opacity: 0.72;
  }

  .slot-face.highlighted {
    color: var(--text);
  }

  .slot-face.highlighted .slot-icon {
    color: var(--accent-text);
  }

  .slot-face.urgent,
  .slot-face.urgent .slot-icon {
    color: var(--danger);
  }

  .slot-face.hovered {
    color: var(--text);
    opacity: 1;
    transform: translate(-50%, -50%) scale(1.05);
  }

  .slot-face.hovered .slot-icon {
    color: var(--accent-text);
  }

  .slot-face.urgent.hovered .slot-icon {
    color: var(--danger);
  }

  .slot-icon {
    display: grid;
    place-items: center;
    line-height: 1;
  }

  .slot-label {
    font-size: 11px;
    font-weight: 600;
    line-height: 1.15;
    letter-spacing: -0.01em;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .slot-face.inner .slot-label {
    font-size: 11.5px;
  }

  .hotkey-pip {
    position: absolute;
    transform: translate(-50%, -50%);
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: var(--radius-xs);
    background: var(--accent);
    color: var(--on-accent);
    font-size: 10px;
    font-weight: 700;
    font-variant-numeric: tabular-nums;
    display: grid;
    place-items: center;
    line-height: 1;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.35);
  }

  .hotkey-pip.urgent {
    background: var(--danger);
    color: #fff;
  }

  .hotkey-pip.hovered {
    transform: translate(-50%, -50%) scale(1.1);
  }

  .hub {
    position: absolute;
    left: 50%;
    top: 50%;
    transform: translate(-50%, -50%);
    border-radius: 50%;
    border: 1.5px solid var(--border-strong);
    background: var(--surface-1);
    color: var(--text);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 3px;
    padding: 12px 14px;
    text-align: center;
    cursor: pointer;
    box-shadow: 0 6px 22px rgba(0, 0, 0, 0.36);
    transition: border-color 120ms ease, background 120ms ease;
  }

  .hub.has-context {
    border-color: color-mix(in srgb, var(--accent) 75%, var(--border-strong));
  }

  .hub.urgent {
    border-color: var(--danger);
  }

  .hub:hover {
    background: var(--surface-2);
    border-color: var(--accent);
  }

  .hub-ico {
    display: grid;
    place-items: center;
    color: var(--text-2);
    margin-bottom: 1px;
  }

  .hub-ico.highlighted {
    color: var(--accent-text);
  }

  .hub-ico.urgent {
    color: var(--danger);
  }

  .hub-title {
    font-family: var(--font-display);
    font-size: 13px;
    font-weight: 650;
    line-height: 1.15;
    max-width: 118px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .hub-reason {
    font-size: 10.5px;
    font-weight: 600;
    color: var(--accent-text);
    background: color-mix(in srgb, var(--accent) 16%, transparent);
    border-radius: var(--radius-xs);
    padding: 1px 6px;
    max-width: 120px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .hub-reason.urgent {
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 16%, transparent);
  }

  .hub-desc,
  .hub-detail {
    font-size: 10.5px;
    color: var(--text-3);
    line-height: 1.2;
    max-width: 120px;
    overflow: hidden;
    text-overflow: ellipsis;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
  }

  .hub-hint {
    font-size: 10px;
    color: var(--accent-text);
    font-weight: 600;
    max-width: 120px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    margin-top: 1px;
  }

  .hub-kbd {
    margin-top: 2px;
    font-size: 9.5px;
    font-family: var(--font-mono, ui-monospace, monospace);
    color: var(--text-2);
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-xs);
    padding: 1px 5px;
  }

  .bar {
    margin-top: 6px;
    width: 556px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 10px;
    border-radius: var(--radius-s);
    background: color-mix(in srgb, var(--surface-1) 96%, transparent);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-pop);
  }

  .ctx-pill {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    font-size: 12px;
    color: var(--text-2);
  }

  .dot {
    width: 7px;
    height: 7px;
    border-radius: 2px;
    background: var(--text-3);
    flex: none;
  }

  .dot.active {
    background: var(--accent);
  }

  .dot.urgent {
    background: var(--danger);
  }

  .ctx-label {
    font-weight: 600;
    color: var(--text);
    white-space: nowrap;
  }

  .sep {
    color: var(--text-3);
  }

  .ctx-app {
    color: var(--text-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bar-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: none;
  }

  .bar-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 8px;
    border-radius: var(--radius-xs);
    border: 1px solid var(--border);
    background: var(--surface-2);
    color: var(--text);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: background 100ms ease, border-color 100ms ease;
  }

  .bar-btn:hover {
    background: var(--surface-3);
    border-color: var(--accent);
  }

  .bar-btn.close {
    padding: 4px 6px;
  }

  .bar-btn kbd {
    font-size: 10px;
    font-family: var(--font-mono, ui-monospace, monospace);
    color: var(--text-3);
    background: var(--surface-1);
    border: 1px solid var(--border);
    border-radius: 2px;
    padding: 0 4px;
  }
</style>
