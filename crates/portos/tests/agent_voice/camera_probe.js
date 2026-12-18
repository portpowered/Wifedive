((avatarScript) => {
  window.__gatedBargeIn = { camera: true };
  const clock = [1000, 3999];
  const reads = (window.__probe.cameraClockReads = []);
  let attempts = 0;
  window.__probeCameraFrame = async (call, sendFrame) => {
    const index = attempts++;
    await sendFrame(call, () => {
      const at = clock[index];
      reads.push(at);
      return at;
    });
    if (index === 1) {
      // This marker follows any JPEG sent by either attempt on the ordered channel.
      call.channel.send(JSON.stringify({ type: "probe.camera-finished" }));
    }
  };

  // Run the instrumented avatar script in the same order as the page's other scripts.
  const append = HTMLBodyElement.prototype.appendChild;
  HTMLBodyElement.prototype.appendChild = function (node) {
    if (node instanceof HTMLScriptElement && new URL(node.src, location.href).pathname === "/avatar.js") {
      const source = URL.createObjectURL(new Blob([avatarScript], { type: "text/javascript" }));
      node.src = source;
      node.addEventListener("load", () => URL.revokeObjectURL(source), { once: true });
    }
    return append.call(this, node);
  };
})
