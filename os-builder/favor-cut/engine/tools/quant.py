#!/usr/bin/env python3
"""quant.py FILM CLEAN.npz NOISY.npz LIVE.npz OUT.npu [STEPS] : the small network in whole numbers, for neural modules.

Trains it a little further while its numbers are rounded the way the module rounds them, and writes them down:
points and sums between the layers are 0…255, weights -127…127; a sum becomes a point as ((sum + bias) * mul >> 16) >> shift.
"""
import struct, sys, time, os
import numpy as np, torch, torch.nn as nn, torch.nn.functional as F
sys.argv, ARGS = [sys.argv[0], *sys.argv[1:4], 'x'], sys.argv
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from student import Teacher, Student, load, batch, D
STEPS = int(ARGS[6]) if len(ARGS) > 6 else 12000


def ste(x, y):
    return x + (y - x).detach()


class Whole(nn.Module):
    """The student with rounded numbers. scale[i] is what one unit after layer i is worth."""
    def __init__(s, live):
        super().__init__()
        s.net = Student().to(D)
        s.net.load_state_dict({k: torch.tensor(v) for k, v in live.items()})
        s.layers = [s.net.head, *s.net.body, s.net.tail]
        s.scale = nn.Parameter(torch.ones(len(s.layers), device=D))

    @torch.no_grad()
    def measure(s, x):
        y, out = x, []
        for i, l in enumerate(s.layers):
            y = l(y)
            if i < len(s.layers) - 1:
                y = F.relu(y); out.append(torch.quantile(y.flatten()[::97].float(), .9999).item() / 255)
        return out + [1 / 255]

    def forward(s, x):
        y = ste(x, torch.round(x * 255) / 255)
        up = F.interpolate(y, scale_factor=2, mode='bilinear', align_corners=False)
        for i, l in enumerate(s.layers):
            w, last = l.weight, i == len(s.layers) - 1
            k = w.detach().abs().amax((1, 2, 3), keepdim=True).clamp_min(1e-6) / 127
            w = ste(w, torch.round(w / k) * k)
            y = F.conv2d(y, w, l.bias, l.stride, l.padding)
            v = s.scale[i].abs() if not last else torch.tensor(1 / 255, device=D)
            q = y / v
            q = q.clamp(-127, 127) if last else q.clamp(0, 255)
            y = ste(q, torch.round(q)) * v
        return F.pixel_shuffle(y, 4) + up

    def write(s, path):
        out = [struct.pack('<4sIII', b'FNPU', 1, len(s.layers), 48)]
        before = 1 / 255
        for i, l in enumerate(s.layers):
            last = i == len(s.layers) - 1
            w, b = l.weight.detach().double().cpu().numpy(), l.bias.detach().double().cpu().numpy()
            after = 1 / 255 if last else abs(s.scale[i].item())
            k = np.maximum(np.abs(w).max((1, 2, 3)), 1e-6) / 127
            q = np.clip(np.round(w / k[:, None, None, None]), -127, 127).astype(np.int8)
            m = before * k / after  # one unit of the sum in units of the result
            shift = np.clip(np.floor(-np.log2(m)).astype(int), 0, 31)
            mul = np.round(m * 2. ** (shift + 16)).astype(np.int64)
            over = mul > 65535
            mul[over] //= 2; shift[over] -= 1
            assert (mul > 0).all() and (mul < 65536).all() and (shift >= 0).all()
            bias = np.round(b / (before * k) + .5 / m).astype(np.int64)
            assert np.abs(bias).max() < 2 ** 30
            # Weights as the module reads them: for eight results at a time, every input group of four bytes in turn.
            if i == 0:  # colour, row of the 4x4 window; the four bytes are its columns
                g = q.reshape(48, 12, 4)
            else:       # row, column of the 3x3 window, group; the four bytes are neighbouring channels
                g = q.transpose(0, 2, 3, 1).reshape(48, 9 * 12, 4)
            g = g.reshape(6, 8, -1, 4).transpose(0, 2, 1, 3)
            out += [struct.pack('<IIII', g.shape[1], int(last), 0, 0), bias.astype('<i4').tobytes(), mul.astype('<u4').tobytes(), shift.astype('<u4').tobytes(), g.tobytes()]
            before = after
        open(path, 'wb').write(b''.join(out))


if __name__ == '__main__':
    a, b = dict(np.load(ARGS[2])), dict(np.load(ARGS[3]))
    teacher = Teacher(a, b, .3).to(D).half().eval()
    live = dict(np.load(ARGS[4]))
    exact = Student().to(D); exact.load_state_dict({k: torch.tensor(v) for k, v in live.items()})
    frames = load(ARGS[1], 400).pin_memory()
    net = Whole(live)
    torch.manual_seed(1); np.random.seed(1)
    s = np.array([net.measure(batch(frames, 24, 96)) for _ in range(40)])
    net.scale.data = torch.tensor(np.quantile(s, .8, axis=0), dtype=torch.float32, device=D)
    fft = lambda t: torch.view_as_real(torch.fft.rfft2(t.float(), norm='ortho'))
    db = lambda p, q: -10 * torch.log10(F.mse_loss(p.float().clamp(0, 1), q.float().clamp(0, 1))).item()

    @torch.no_grad()
    def check(what):
        torch.manual_seed(7); np.random.seed(7); r = []
        for _ in range(60):
            x = batch(frames, 16, 128); y = F.avg_pool2d(teacher(x.half()).float().clamp(0, 1), 2)
            r.append((db(exact(x), y), db(net(x), y), db(net(x), exact(x)), db(F.interpolate(x, scale_factor=2, mode='bicubic'), y)))
        e, n, d, c = np.mean(r, 0)
        print(f'{what}: exact {e:.2f} dB, whole numbers {n:.2f} dB, bicubic {c:.2f} dB; between the two {d:.2f} dB', flush=True)
    check('before')
    opt = torch.optim.Adam([{'params': net.net.parameters(), 'lr': 1e-4}, {'params': [net.scale], 'lr': 1e-5}], betas=(.9, .99))
    plan = torch.optim.lr_scheduler.CosineAnnealingLR(opt, max(STEPS, 1), 1e-6)
    for step in range(1, STEPS + 1):
        x = batch(frames, 24, 96)
        with torch.no_grad():
            y = F.avg_pool2d(teacher(x.half()).float().clamp(0, 1), 2)
        z = net(x)
        loss = F.l1_loss(z, y) + .05 * F.l1_loss(fft(z), fft(y))
        opt.zero_grad(set_to_none=True); loss.backward()
        nn.utils.clip_grad_norm_(net.net.parameters(), .5); opt.step(); plan.step()
        if step % 4000 == 0: check(step)
    net.write(ARGS[5])
    print('written', ARGS[5], os.path.getsize(ARGS[5]))
