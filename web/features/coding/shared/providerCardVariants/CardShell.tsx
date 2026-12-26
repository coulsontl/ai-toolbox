import React from 'react';
import { Card, Tooltip } from 'antd';
import { HolderOutlined } from '@ant-design/icons';
import { useSortable } from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { useTranslation } from 'react-i18next';
import { ManagementCheckbox } from '@/features/coding/shared/management';
import {
  PROVIDER_CARD_SHADOW,
  PROVIDER_CARD_SHADOW_HOVER,
  resolveProviderAccentChrome,
} from './cardChrome';

interface CardShellProps {
  /** Sortable id; without one the handle is omitted and the card is pinned. */
  sortableId?: string;
  draggable?: boolean;
  /** Renders a checkbox instead of the drag handle. */
  selectable?: boolean;
  selected?: boolean;
  onSelectChange?: (checked: boolean) => void;
  /**
   * Why this card cannot be picked in selection mode. Set while selection mode
   * is on and the row is ineligible: the checkbox still renders — greyed out,
   * with this sentence on hover — instead of vanishing.
   *
   * A missing control reads as a bug ("why has this one no checkbox?"); a
   * disabled one that explains itself reads as a rule. The same reasoning as
   * `dragDisabledBySort`'s tooltip.
   */
  selectDisabledReason?: string;
  /** Renders the whole card at reduced opacity. */
  dimmed?: boolean;
  /**
   * Chrome accent, mirroring the four bespoke cards this shell replaced:
   *
   * - `applied` — this is the provider currently in effect (primary border,
   *   selected background).
   * - `gatewayPrimary` — this is the failover P0 provider (success border,
   *   success-tinted gradient). Wins over `applied`: a provider can be both,
   *   and the gateway role is the more specific fact.
   *
   * Batch selection wins over both — the user is acting on the selection, and a
   * selected card that does not look selected is the worse failure.
   */
  accent?: 'applied' | 'gatewayPrimary';
  /** The card body. */
  children: React.ReactNode;
}

/**
 * The frame every provider card style shares: drag registration, the handle or
 * selection checkbox, and the card chrome.
 *
 * Kept as one component because these three are the parts that must stay
 * identical across styles — a card that forgets `setNodeRef` cannot be dragged,
 * and one that reimplements the handle drifts in cursor and hit area. The
 * *content* layout is what the three styles differ on, and that is left to
 * them.
 */
/**
 * The drag handle's own affordances: the grip is a small, low-contrast target,
 * so it lights up and gains a fill only while the pointer is over it. Without
 * that feedback the handle is hard to find and gives no sign it is grabbed.
 *
 * Kimi's card carried this (`.dragHandle:hover`); the other bespoke cards did
 * not. It belongs here rather than in the caller: it describes how the handle
 * behaves, which is `CardShell`'s job, and every consumer gets it at once.
 */
const dragHandleStyle: React.CSSProperties = {
  cursor: 'grab',
  padding: '4px 2px',
  display: 'flex',
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color-text-tertiary)',
  borderRadius: 4,
  flexShrink: 0,
  touchAction: 'none',
  transition: 'color 0.2s ease, background-color 0.2s ease',
};

const CardShell: React.FC<CardShellProps> = ({
  sortableId,
  draggable = false,
  selectable = false,
  selected = false,
  onSelectChange,
  selectDisabledReason,
  dimmed = false,
  accent,
  children,
}) => {
  const { t } = useTranslation();

  // `useSortable` must run on every render, so a card rendered without an id
  // still registers — under a placeholder, disabled.
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: sortableId ?? 'provider-card',
    disabled: !draggable,
  });

  const style: React.CSSProperties = {
    transform: CSS.Transform.toString(transform),
    transition,
    opacity: isDragging ? 0.5 : dimmed ? 0.6 : 1,
  };

  // In selection mode every card owns the left slot: an eligible one gets a live
  // checkbox, an ineligible one a disabled checkbox carrying its reason. The
  // handle only claims the slot when selection mode is off.
  const inSelectionMode = selectable || Boolean(selectDisabledReason);
  const showHandle = draggable && !inSelectionMode;

  const isSelected = selectable && selected;
  const { borderColor, background } = resolveProviderAccentChrome(accent, isSelected);

  // The ref is attached even when dragging is off: dnd-kit measures the node to
  // compute transforms, and an unregistered node cannot be dragged the moment
  // the parent re-enables it.
  return (
    // `data-provider-id` is the locate target of the provider list's
    // "定位" action (`ProviderListSection` queries it, scrolls to the card and
    // flashes it). It reuses `sortableId` because that already *is* the
    // provider's identity inside the list — dnd-kit requires it to be unique
    // there, which is exactly the guarantee the locate query needs.
    //
    // The bottom margin lives on the wrapper, not the Card: the wrapper is
    // what carries that attribute and the flash ring, so its box has to be the
    // card's box. It used to sit on the Card, which left the gap *inside* the
    // wrapper (a flex item does not collapse its child's margin) and would have
    // drawn the ring 12px below the card. Each card still spaces itself, so the
    // gap still survives a reorder among its siblings.
    <div ref={setNodeRef} data-provider-id={sortableId} style={{ ...style, marginBottom: 12 }}>
      <Card
        style={{
          borderColor,
          background,
          boxShadow: PROVIDER_CARD_SHADOW,
          transition: 'box-shadow 0.16s ease',
        }}
        /* 16, matching every provider card that has not migrated yet
           (claudedesktop / geminicli / grok) and what claudecode and codex used
           before they moved onto this shell. The shell had inherited 8/12 from
           `components/common/ProviderCard` — a different, older card — so every
           migrated tab lost 8px of vertical padding and 4px horizontal without
           anything saying so (2026-10-08 report: "the new shared provider
           card's vertical margins are smaller than before"). */
        styles={{ body: { padding: 16 } }}
        onMouseEnter={(event) => {
          event.currentTarget.style.boxShadow = PROVIDER_CARD_SHADOW_HOVER;
        }}
        onMouseLeave={(event) => {
          event.currentTarget.style.boxShadow = PROVIDER_CARD_SHADOW;
        }}
      >
        <div style={{ display: 'flex', alignItems: 'flex-start', gap: 12 }}>
          {inSelectionMode ? (
            <div style={{ display: 'flex', alignItems: 'center', padding: '4px 0' }}>
              {/* A `<span>` host: a disabled input swallows the hover itself, so
                  the reason would never reach the tooltip. */}
              <Tooltip title={selectable ? undefined : selectDisabledReason}>
                <span style={{ display: 'inline-flex' }}>
                  <ManagementCheckbox
                    checked={selected}
                    disabled={!selectable}
                    ariaLabel={selectable
                      ? t('common.batch.selectItem')
                      : (selectDisabledReason ?? t('common.batch.selectUnavailable'))}
                    onChange={onSelectChange ?? (() => {})}
                  />
                </span>
              </Tooltip>
            </div>
          ) : showHandle ? (
            <div
              {...attributes}
              {...listeners}
              // The card's own grip, as opposed to the model rows' grips
              // (`ModelItem`) that live inside this card. Both are
              // `HolderOutlined`, so "the grip in this card" is ambiguous the
              // moment a card shows its model list — and the model list is open
              // by default now, which is exactly how the drag suite's
              // non-custom-mode check found itself grabbing a model row.
              data-provider-card-handle
              style={{
                ...dragHandleStyle,
                cursor: isDragging ? 'grabbing' : 'grab',
                color: isDragging ? 'var(--color-text-primary)' : dragHandleStyle.color,
                background: isDragging ? 'var(--color-fill-secondary)' : undefined,
              }}
              onMouseEnter={(event) => {
                event.currentTarget.style.color = 'var(--color-text-primary)';
                event.currentTarget.style.background = 'var(--color-fill-secondary)';
              }}
              onMouseLeave={(event) => {
                event.currentTarget.style.color = 'var(--color-text-tertiary)';
                event.currentTarget.style.background = '';
              }}
            >
              <HolderOutlined style={{ fontSize: 16 }} />
            </div>
          ) : null}

          <div style={{ flex: 1, minWidth: 0 }}>{children}</div>
        </div>
      </Card>
    </div>
  );
};

export default CardShell;
