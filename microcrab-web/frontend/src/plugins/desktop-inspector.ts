/** Desktop inspector controls its own visibility, independently of the web rail. */
let mounted = 0;

export function isDesktopPluginInspectorOpen() {
  return mounted > 0;
}

export function openDesktopPluginInspector() {
  mounted += 1;
  return () => {
    mounted -= 1;
  };
}
