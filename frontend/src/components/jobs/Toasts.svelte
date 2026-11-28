<script lang="ts">
  export interface ToastItem {
    id: string;
    type: 'info' | 'success' | 'warning' | 'error';
    message: string;
  }

  interface Props {
    toasts: ToastItem[];
    onDismissToast?: (id: string) => void;
  }

  let {
    toasts,
    onDismissToast,
  }: Props = $props();
</script>

<div class="toast-container" aria-live="polite" aria-atomic="false">
  {#each toasts as t (t.id)}
    <div class="toast toast-{t.type}" role="status">
      <div class="toast-content">
        <span class="toast-dot dot-{t.type}"></span>
        <span class="toast-text">{t.message}</span>
      </div>
      {#if onDismissToast}
        <button
          type="button"
          class="btn-toast-close"
          onclick={() => onDismissToast(t.id)}
          aria-label="Dismiss notification"
        >
          ✕
        </button>
      {/if}
    </div>
  {/each}
</div>

<style>
  .toast-container {
    position: fixed;
    bottom: 1.5rem;
    right: 1.5rem;
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
    z-index: 950;
    pointer-events: none;
    max-width: 380px;
    width: 100%;
  }

  .toast {
    pointer-events: auto;
    background: var(--bg-1);
    border: 1px solid var(--border);
    border-radius: var(--radius, 8px);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.4);
    padding: 0.75rem 1rem;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    font-size: 0.85rem;
    color: var(--text);
    transition: transform var(--fast), opacity var(--fast);
  }

  .toast-content {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
  }

  .toast-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
  }

  .dot-info { background: var(--info); }
  .dot-success { background: var(--success); }
  .dot-warning { background: var(--warning); }
  .dot-error { background: var(--danger); }

  .toast-text {
    line-height: 1.35;
    word-break: break-word;
  }

  .btn-toast-close {
    background: none;
    border: none;
    color: var(--text-muted);
    cursor: pointer;
    padding: 2px 6px;
    border-radius: 3px;
    font-size: 0.85rem;
    transition: color var(--fast);
  }

  .btn-toast-close:hover {
    color: var(--text);
  }

  .btn-toast-close:focus-visible {
    outline: 2px solid var(--focus-ring);
  }
</style>
