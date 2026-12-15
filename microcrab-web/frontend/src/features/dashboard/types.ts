/**
 * Dashboard Chart Data Contracts
 */

export type ModelMetricMode = "token" | "cost";

export interface ModelDistribution {
  model: string;
  platform: string;
  req: number;
  tokenStr: string;
  tokenVal: number;
  actual: string;
  actualVal: number;
  std: string;
  stdVal: number;
  color: string;
}

export interface TrendPoint {
  label: string;
  input: number;
  output: number;
  cacheCreate: number;
  cacheRead: number;
  hitRate: number;
}
