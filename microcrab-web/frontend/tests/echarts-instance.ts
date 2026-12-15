// Resolve through the same Vite module graph as the renderer so both use
// the same instance registry, including after dependency optimization.
export { getInstanceByDom } from "echarts/core";
