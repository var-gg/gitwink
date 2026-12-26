import { parseDiffView } from "./diffView";

self.onmessage = (event: MessageEvent<string>) => {
  self.postMessage(parseDiffView(event.data));
};
