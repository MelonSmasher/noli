export const resolveLocalOrigin = (port: number): string => `http://127.0.0.1:${port}`;

export const headlessServeOutput = (input: { readonly port: number; readonly pairingUrl: string }): string =>
  `T3 Code server is ready.\nLocal URL: ${resolveLocalOrigin(input.port)}\nPairing URL: ${input.pairingUrl}\n`;
