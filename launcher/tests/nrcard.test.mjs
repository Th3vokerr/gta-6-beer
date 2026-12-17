import assert from 'node:assert/strict'
import test from 'node:test'
import { neuralRenderingCard } from '../src/controls.ts'

// The same names as the game's own check (`card` in crates/beer-gpu/src/dlss/nr/runtime.rs).
test('GeForce RTX 20 to 50 cards take their model', () => {
  for (const name of [
    'NVIDIA GeForce RTX 2050 Laptop GPU', 'GeForce RTX 2080Ti', 'nvidia geforce rtx 3060',
    'GeForce RTX 3070 Ti Laptop GPU', 'NVIDIA GeForce RTX 4080 SUPER', 'NVIDIA GeForce RTX 4090D',
  ]) assert.equal(neuralRenderingCard(name), 'legacy', name)
  for (const name of ['NVIDIA GeForce RTX 5090 Laptop GPU', 'GeForce RTX 5070 Ti', 'NVIDIA GeForce RTX 5080\0']) {
    assert.equal(neuralRenderingCard(name), 'blackwell', name)
  }
})

test('workstation RTX cards are named by their full family branding', () => {
  for (const name of [
    'RTX A400', 'RTX A500 Laptop GPU', 'RTX A1000 6GB Laptop GPU', 'RTX A2000', 'RTX A2000 8GB Laptop GPU',
    'RTX A2000 12GB', 'RTX A3000 12GB Laptop GPU', 'RTX A4000 Mobile', 'NVIDIA RTX A4500',
    '  nViDia  rTx\ta4500 Laptop GPU\0\0', 'RTX A5000', 'RTX A5500 Mobile GPU', 'RTX A6000',
    'RTX 2000 Ada Generation', 'RTX 3000 Ada Generation Laptop GPU', 'RTX 3500 Ada Laptop GPU',
    'NVIDIA RTX 4000 Ada Generation', 'RTX 4000 SFF Ada Generation', 'RTX 5000 Ada', 'RTX 6000 ADA GENERATION',
  ]) assert.equal(neuralRenderingCard(name), 'legacy', name)
  for (const name of [
    'RTX PRO 500 Blackwell Generation Laptop GPU', 'RTX PRO 1000 Blackwell Mobile', 'RTX PRO 2000 Blackwell',
    'RTX PRO 3000 Blackwell Laptop GPU', 'RTX PRO 4000 Blackwell SFF Edition', 'RTX PRO 4500 Blackwell',
    ' nvidia RTX pro  5000 Blackwell Generation Laptop GPU ', 'NVIDIA RTX PRO 6000 Blackwell Workstation Edition',
    'RTX PRO 6000 Blackwell Max-Q Workstation Edition',
  ]) assert.equal(neuralRenderingCard(name), 'blackwell', name)
})

test('other cards and look-alike names take none', () => {
  for (const name of [
    'NVIDIA GeForce GTX 1080 Ti', 'GeForce GTX 1660 SUPER', 'GeForce GTX 2080', 'GeForce RTX 1090', 'GeForce RTX 2000',
    'GeForce RTX 6090', 'GeForce RTX 4090fake', 'GeForce RTX 5000', 'GeForce RTX 50900', 'RTX 5000', 'RTX 4000 SFF',
    'GeForce RTX 5000 Ada', 'NVIDIA Quadro RTX 5000', 'NVIDIA XRTX A4500', 'RTX A4500fake', 'RTX A45000', 'RTX A9999',
    'RTX A4500 Laptop GPU extra', 'RTX A4500 Blackwell', 'RTX 5000 SFF Ada Generation', 'RTX 5000 AdaFake',
    'RTX 5000 Ada GenerationX', 'RTX 9000 Ada Generation', 'RTX PRO 6000', 'RTX PRO 6000 Ada Generation',
    'RTX PRO 6000 BlackwellFake', 'RTX PRO 6000 Blackwell Server Edition',
    'RTX PRO 6000 Blackwell Workstation Edition Laptop GPU', 'RTX PRO 60000 Blackwell', 'RTX PRO 7000 Blackwell',
    'RTX 5000 Blackwell', 'AMD Radeon RX 7900 XTX', '',
  ]) assert.equal(neuralRenderingCard(name), null, name)
})
