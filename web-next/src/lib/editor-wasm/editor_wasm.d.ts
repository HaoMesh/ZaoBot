/* tslint:disable */
/* eslint-disable */

/**
 * Phase 2 自绘编辑器的文档缓冲，现在是 ropey 的最小外壳。
 */
export class EditorBuffer {
    free(): void;
    [Symbol.dispose](): void;
    get_text(): string;
    /**
     * 0 基行号；越界返回 `undefined`。
     */
    line_at(line: number): string | undefined;
    line_count(): number;
    constructor();
    set_text(text: string): void;
}

/**
 * 返回 `HighlightLine[]`：每行 `{ tokens: [{ text, scope, color }] }`。
 *
 * 未知语言返回纯文本 token；前端加载失败时自行回退 Shiki。
 */
export function highlight(text: string, language: string): any;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_editorbuffer_free: (a: number, b: number) => void;
    readonly editorbuffer_get_text: (a: number, b: number) => void;
    readonly editorbuffer_line_at: (a: number, b: number, c: number) => void;
    readonly editorbuffer_line_count: (a: number) => number;
    readonly editorbuffer_new: () => number;
    readonly editorbuffer_set_text: (a: number, b: number, c: number) => void;
    readonly highlight: (a: number, b: number, c: number, d: number) => any;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export: (a: number, b: number, c: number) => void;
    readonly __wbindgen_export2: (a: number, b: number) => number;
    readonly __wbindgen_export3: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
