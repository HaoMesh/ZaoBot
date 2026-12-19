import { clsx, type ClassValue } from "clsx"
import { twMerge } from "tailwind-merge"

// 白名单内的经典组合：clsx + tailwind-merge（不引 cn 包）。
export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs))
}
