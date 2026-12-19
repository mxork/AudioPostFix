"""Level in dBFS per frequency band over time. usage: levels.py FILE START LEN [MS]"""
import subprocess, sys
import numpy as np

SR = 48000
path, start, length = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
ms = float(sys.argv[4]) if len(sys.argv) > 4 else 10
raw = subprocess.run(
    ["ffmpeg", "-nostdin", "-v", "error", "-ss", str(start), "-t", str(length), "-i", path, "-ac", "1", "-ar", str(SR), "-f", "f32le", "-"],
    stdout=subprocess.PIPE, check=True).stdout
x = np.frombuffer(raw, np.float32)
bands = [(0, 60), (60, 200), (200, 400), (400, 800), (800, 3000), (3000, 8000), (8000, 20000)]
spec, hz = np.fft.rfft(x), np.fft.rfftfreq(len(x), 1 / SR)
parts = [np.fft.irfft(np.where((hz >= a) & (hz < b), spec, 0), len(x)) for a, b in bands]
print("   time " + " ".join(f"{a}-{b}".rjust(10) for a, b in bands))
n = int(ms * SR / 1000)
for i in range(0, len(x) - n + 1, n):
    print(f"{start + i / SR:7.3f} " + " ".join(f"{10 * np.log10((p[i:i + n] ** 2).mean() + 1e-12):10.0f}" for p in parts))
