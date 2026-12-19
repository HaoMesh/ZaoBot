/* @novnc/novnc 1.6.0 ships JavaScript only (no TypeScript types). 声明查看器
 * 用到的最小面：RFB 构造函数、断开与 EventTarget 事件。避免为了类型引入
 * @types/novnc 或额外依赖。 */

declare module '@novnc/novnc/lib/rfb.js' {
  export interface RFBCredentials {
    username?: string
    password?: string
    target?: string
  }

  export interface RFBOptions {
    /** 预先提供凭据，避免 credentialsrequired 弹窗。 */
    credentials?: RFBCredentials
    /** 会话共享；默认 true。 */
    shared?: boolean
    repeaterID?: string
    /** 传给 WebSocket 的子协议；默认空数组。 */
    wsProtocols?: string[]
    /** 画布随容器缩放；默认 false。 */
    scaleViewport?: boolean
    /** 允许向服务端请求调整桌面尺寸；默认 false。 */
    resizeSession?: boolean
    /** 只读观看。 */
    viewOnly?: boolean
    clipViewport?: boolean
    dragViewport?: boolean
    focusOnClick?: boolean
    showDotCursor?: boolean
    background?: string
    qualityLevel?: number
    compressionLevel?: number
  }

  export default class RFB extends EventTarget {
    constructor(target: HTMLElement, urlOrChannel: string, options?: RFBOptions)
    /** 主动断开；可重复调用。 */
    disconnect(): void
    focus(options?: FocusOptions): void
    blur(): void
    sendCredentials(credentials: RFBCredentials): void
    sendClipboard(text: string): void
    get screen(): HTMLElement
    get viewOnly(): boolean
    set viewOnly(value: boolean)
    get scaleViewport(): boolean
    set scaleViewport(value: boolean)
    get resizeSession(): boolean
    set resizeSession(value: boolean)
  }
}
