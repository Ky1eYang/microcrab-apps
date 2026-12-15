import { validateBlockTextVariant } from "../schema";
import {
  LIMITS,
  type BlockTextVariant,
  type Json,
  type PluginResult,
} from "../types";

export interface DecorationSnapshot {
  settledBlocks: [string, ...string[]][];
  ownedVariants: [string, string][];
  ownedSlots: [string, string][];
}

export interface VariantMutationPlan {
  retirements: { block_id: string; variant_id: string }[];
  commit: () => void;
}

export interface SettledEvictionCallbacks {
  retireVariantSurfaces: (
    blockId: string,
    pluginId?: string,
    variantId?: string,
  ) => void;
  deleteSlotsForBlock: (blockId: string) => void;
  evictLiveBlockSurfaces: (blockId: string) => void;
}

/** Retains bounded settled assistant block history and plugin block text variants. */
export class VariantRetention {
  private variants = new Map<string, BlockTextVariant & { pluginId: string }>();
  private settled = new Map<string, { payload: Json; bytes: number }>();
  private settledBytes = 0;

  get settledSize(): number {
    return this.settled.size;
  }

  hasSettled(blockId: string): boolean {
    return this.settled.has(blockId);
  }

  settledPayloads(): Json[] {
    return [...this.settled.values()].map((entry) => entry.payload);
  }

  settledIdentities(): DecorationSnapshot["settledBlocks"] {
    return [...this.settled.entries()].map(([id, { payload }]) => {
      if (payload && typeof payload === "object" && !Array.isArray(payload) &&
          payload.kind === "text" && payload.role === "assistant" &&
          payload.text_truncated !== true && typeof payload.text === "string" && payload.text &&
          typeof payload.source_digest === "string" && typeof payload.history_revision === "string")
        return [id, payload.source_digest, payload.history_revision];
      return [id];
    });
  }

  ownedIdentities(pluginId: string): [string, string][] {
    return [...this.variants.values()]
      .filter((variant) => variant.pluginId === pluginId)
      .map((variant) => [variant.block_id, variant.variant_id]);
  }

  hasVariant(pluginId: string, blockId: string, variantId: string): boolean {
    return this.variants.has(JSON.stringify([pluginId, blockId, variantId]));
  }

  clear(): void {
    this.variants.clear();
    this.settled.clear();
    this.settledBytes = 0;
  }

  clearPluginVariants(pluginId: string): void {
    for (const [key, variant] of this.variants)
      if (variant.pluginId === pluginId) this.variants.delete(key);
  }

  getBlockVariants(
    blockId: string,
    sourceText: string | undefined,
    isPluginReady: (pluginId: string) => boolean,
  ): readonly (BlockTextVariant & { pluginId: string })[] {
    const source = this.settled.get(blockId)?.payload;
    if (
      !source ||
      typeof source !== "object" ||
      Array.isArray(source) ||
      (sourceText !== undefined && source.text !== sourceText)
    )
      return [];
    return [...this.variants.values()].filter(
      (variant) =>
        variant.block_id === blockId &&
        isPluginReady(variant.pluginId) &&
        variant.source_digest === source.source_digest &&
        variant.history_revision === source.history_revision,
    );
  }

  private variantBytes(variants = this.variants): number {
    return new TextEncoder().encode(JSON.stringify([...variants.values()]))
      .byteLength;
  }

  planMutations(
    pluginId: string,
    additionsInput: PluginResult["block_variants"],
    removalsInput: PluginResult["remove_block_variants"],
    invocation?: DecorationSnapshot,
  ): VariantMutationPlan {
    const variants = new Map(this.variants);
    const retirements: { block_id: string; variant_id: string }[] = [];
    if (additionsInput === undefined && removalsInput === undefined) {
      return { retirements, commit: () => {} };
    }
    if (
      (additionsInput?.length ?? 0) > 128 ||
      (removalsInput?.length ?? 0) > 128
    )
      throw new Error("block variant per-call quota exceeds 128");
    const removals = new Set<string>();
    for (const removal of removalsInput ?? []) {
      const key = JSON.stringify([
        pluginId,
        removal.block_id,
        removal.variant_id,
      ]);
      if (removals.has(key)) throw new Error("duplicate block variant removal");
      removals.add(key);
      if (!variants.has(key)) {
        if (!this.settled.has(removal.block_id) && invocation?.ownedVariants.some(
          ([block, variant]) => block === removal.block_id && variant === removal.variant_id,
        )) continue;
        throw new Error(
          "block variant removal does not address an existing owned variant",
        );
      }
      variants.delete(key);
      retirements.push(removal);
    }
    const additions = new Set<string>();
    for (const variant of additionsInput ?? []) {
      validateBlockTextVariant(variant);
      const key = JSON.stringify([
        pluginId,
        variant.block_id,
        variant.variant_id,
      ]);
      if (additions.has(key) || removals.has(key))
        throw new Error("duplicate or conflicting block variant identity");
      additions.add(key);
      const source = this.settled.get(variant.block_id)?.payload;
      if (!source && invocation?.settledBlocks.some(
        ([id, digest, history]) => id === variant.block_id &&
          digest === variant.source_digest && history === variant.history_revision,
      )) continue;
      if (
        !source ||
        typeof source !== "object" ||
        Array.isArray(source) ||
        source.kind !== "text" ||
        source.role !== "assistant" ||
        source.text_truncated === true ||
        typeof source.text !== "string" ||
        !source.text ||
        variant.source_digest !== source.source_digest ||
        variant.history_revision !== source.history_revision
      )
        throw new Error(
          "block variant does not match a current untruncated settled assistant text source",
        );
      variants.set(key, { ...variant, pluginId });
    }
    if (
      variants.size > 512 ||
      this.settledBytes + this.variantBytes(variants) > LIMITS.retainedBytes
    )
      throw new Error("block variant retained count or byte quota exceeded");
    return {
      retirements,
      commit: () => {
        this.variants = variants;
      },
    };
  }

  rememberSettled(payload: Json, callbacks: SettledEvictionCallbacks): void {
    if (
      !payload ||
      typeof payload !== "object" ||
      Array.isArray(payload) ||
      typeof payload.block_id !== "string"
    )
      throw new Error("settled block requires block_id");
    const bytes = new TextEncoder().encode(JSON.stringify(payload)).length,
      previous = this.settled.get(payload.block_id);
    if (previous) {
      this.settledBytes -= previous.bytes;
      if (JSON.stringify(previous.payload) !== JSON.stringify(payload)) {
        for (const [key, variant] of this.variants)
          if (variant.block_id === payload.block_id) {
            this.variants.delete(key);
            callbacks.retireVariantSurfaces(
              variant.block_id,
              variant.pluginId,
              variant.variant_id,
            );
          }
      }
    }
    this.settled.delete(payload.block_id);
    this.settled.set(payload.block_id, {
      payload: structuredClone(payload),
      bytes,
    });
    this.settledBytes += bytes;
    while (
      this.settled.size > 512 ||
      this.settledBytes + this.variantBytes() > LIMITS.retainedBytes - 16384
    ) {
      const first = this.settled.entries().next().value;
      if (!first) break;
      const [id, entry] = first;
      this.settled.delete(id);
      this.settledBytes -= entry.bytes;
      for (const [key, variant] of this.variants)
        if (variant.block_id === id) this.variants.delete(key);
      callbacks.retireVariantSurfaces(id);
      callbacks.deleteSlotsForBlock(id);
      callbacks.evictLiveBlockSurfaces(id);
    }
  }
}
