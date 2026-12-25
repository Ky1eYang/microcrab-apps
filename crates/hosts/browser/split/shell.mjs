// This bridge runs only inside an isolated shell Worker. A failed continuation
// is terminal. Retrying a suspended import could repeat an external effect.
export async function createShell(bytes, dispatch, stepBudget) {
  if (!Number.isSafeInteger(stepBudget) || stepBudget <= 0) throw Error('A positive step budget is required');
  const encoder = new TextEncoder(), decoder = new TextDecoder('utf-8', { fatal: true });
  let wasm, stack, pending, reply, busy = false, failed = false;
  const memory = () => new Uint8Array(wasm.memory.buffer);

  function invoke(ptr, len, body, size, out, capacity) {
    if (wasm.asyncify_get_state() === 2) {
      wasm.asyncify_stop_rewind();
      if (!reply) throw Error('Unexpected shell rewind');
      const { meta, data } = reply;
      reply = undefined;
      const length = 4 + meta.length + data.length;
      if (length > capacity) throw Error('Broker reply exceeds frame capacity');
      new DataView(wasm.memory.buffer).setUint32(out, meta.length, true);
      memory().set(meta, out + 4);
      memory().set(data, out + 4 + meta.length);
      return length;
    }
    if (pending || wasm.asyncify_get_state() !== 0) throw Error('Nested shell suspension');
    const request = JSON.parse(decoder.decode(memory().subarray(ptr, ptr + len)));
    if (request.kind === 'workspace' && size > 4 * 1024 * 1024)
      throw Error('Shell file exceeds workspace limit');
    pending = { ...request, body: memory().slice(body, body + size) };
    wasm.asyncify_start_unwind(stack);
    return 0;
  }

  const { instance } = await WebAssembly.instantiate(bytes, { broker: { invoke } });
  wasm = instance.exports;
  stack = wasm.stack();
  const end = stack + wasm.stack_size();

  async function command(value) {
    if (failed) throw Error('Discard failed shell instance');
    if (busy) throw Error('Shell command already in progress');
    busy = true;
    try {
      const input = encoder.encode(JSON.stringify(value.Directory?.path ?? value));
      const address = wasm.input(input.length);
      if (!address) throw Error('Shell input exceeds frame capacity');
      memory().set(input, address);
      new Uint32Array(wasm.memory.buffer, stack, 2).set([stack + 8, end]);
      let length = value.Directory ? wasm.directory(Boolean(value.Directory.create)) : wasm.run();
      while (wasm.asyncify_get_state() === 1) {
        wasm.asyncify_stop_unwind();
        const top = new DataView(wasm.memory.buffer).getUint32(stack, true);
        if (!pending || top < stack + 8 || top > end) throw Error('Shell continuation stack exhausted');
        const request = pending;
        pending = undefined;
        const { body = new Uint8Array(), ...metadata } = await dispatch(request);
        if (!(body instanceof Uint8Array) || !Number.isInteger(metadata.status))
          throw Error('Broker reply must carry byte data and integer status');
        reply = { meta: encoder.encode(JSON.stringify(metadata)), data: body };
        wasm.asyncify_start_rewind(stack);
        length = wasm.run();
      }
      if (wasm.asyncify_get_state() !== 0 || reply) throw Error('Incomplete shell continuation');
      const ptr = wasm.output();
      const events = JSON.parse(decoder.decode(memory().subarray(ptr, ptr + length)));
      if (!Array.isArray(events)) throw Error(events.error);
      return events;
    } catch (error) {
      failed = true;
      throw error;
    } finally {
      busy = false;
    }
  }

  await command({ Init: { step_budget: stepBudget, allowed_hosts: [] } });
  return command;
}
