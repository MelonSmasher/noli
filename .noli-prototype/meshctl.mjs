// Debug client for the helper's control socket: node meshctl.mjs <socket> '<json request>'
import * as net from "node:net";
const [socketPath, request] = process.argv.slice(2);
const socket = net.createConnection(socketPath);
let data = "";
socket.on("connect", () => socket.write(request + "\n"));
socket.on("data", (chunk) => {
  data += chunk;
  if (data.includes("\n")) {
    process.stdout.write(JSON.stringify(JSON.parse(data.split("\n")[0]), null, 2) + "\n");
    socket.destroy();
  }
});
socket.on("error", (error) => {
  console.error("meshctl:", error.message);
  process.exit(1);
});
