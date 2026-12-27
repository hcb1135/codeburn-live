import { defineConfig } from 'tsup'

export default defineConfig({
  entry: ['src/main.ts', 'src/parse-worker.ts'],
  format: ['esm'],
  target: 'node20',
  outDir: 'dist',
  clean: false,
  splitting: false,
  sourcemap: true,
  dts: false,
  external: ['@modelcontextprotocol/sdk', 'zod'],
})
