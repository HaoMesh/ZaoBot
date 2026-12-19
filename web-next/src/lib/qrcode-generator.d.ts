/* qrcode-generator 2.0.4（MIT，Kazuhiko Arase）的本地副本类型声明。
 * 只声明本页用到的 API：默认工厂 + addData/make/isDark。 */

export interface QrCodeInstance {
  addData(data: string, mode?: 'Numeric' | 'Alphanumeric' | 'Byte' | 'Kanji'): void
  make(): void
  getModuleCount(): number
  isDark(row: number, col: number): boolean
}

declare function qrcode(typeNumber: number, errorCorrectionLevel: 'L' | 'M' | 'Q' | 'H'): QrCodeInstance

export default qrcode
