const remotePointerKey = "rill-show-remote-pointer";

export function bindRemotePointerPreference(checkbox: HTMLInputElement, surface: HTMLElement): void {
  try {
    checkbox.checked = localStorage.getItem(remotePointerKey) !== "false";
  } catch {
    checkbox.checked = true;
  }

  const render = () => surface.toggleAttribute("data-hide-remote-pointer", !checkbox.checked);
  render();
  checkbox.addEventListener("change", () => {
    render();
    try {
      localStorage.setItem(remotePointerKey, String(checkbox.checked));
    } catch { /* Apply the choice for this window even if storage is unavailable. */ }
  });
}
