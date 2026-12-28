#!/usr/bin/env python3
"""A small network that learns to redraw like Real-ESRGAN, for cards and NPUs that must keep pace with a running film.

Input: pictures from an open film (Tears of Steel, CC BY 3.0, Blender Foundation), shrunk and spoiled at random.
Answer: what the large network (realesr-general-x4v3, BSD-3-Clause) makes of them, at twice the size of the input.
"""
import subprocess, sys, time, os
import numpy as np, torch, torch.nn as nn, torch.nn.functional as F
torch.backends.cudnn.benchmark = True
D = 'cuda'
FILM, CLEAN, NOISY, OUT = sys.argv[1:5]
STEPS = int(sys.argv[5]) if len(sys.argv) > 5 else 120000


class Teacher(nn.Module):
    def __init__(s, a, b, clean):
        super().__init__()
        s.w = nn.ParameterDict()
        s.ids = sorted({int(k.split('.')[1]) for k in a})
        for k in a:
            s.w[k.replace('.', '_')] = nn.Parameter(torch.tensor(a[k] * clean + b[k] * (1 - clean)).float(), requires_grad=False)

    def forward(s, x):
        y = x
        for i in s.ids:
            w = s.w[f'body_{i}_weight']
            y = F.conv2d(y, w, s.w[f'body_{i}_bias'], padding=w.shape[-1] // 2) if w.ndim == 4 else F.prelu(y, w)
        return F.pixel_shuffle(y, 4) + F.interpolate(x, scale_factor=4, mode='nearest')


class Student(nn.Module):
    """Works at half the size of the input: a quarter of the points, so that every layer costs a quarter."""
    def __init__(s, c=48, n=6):
        super().__init__()
        s.head = nn.Conv2d(3, c, 4, 2, 1)
        s.body = nn.ModuleList([nn.Conv2d(c, c, 3, 1, 1) for _ in range(n)])
        s.tail = nn.Conv2d(c, 48, 3, 1, 1)
        nn.init.zeros_(s.tail.weight); nn.init.zeros_(s.tail.bias)

    def forward(s, x):
        y = F.relu(s.head(x))
        for l in s.body:
            y = F.relu(l(y))
        return F.pixel_shuffle(s.tail(y), 4) + F.interpolate(x, scale_factor=2, mode='bilinear', align_corners=False)


def load(film, count, w=1920, h=800):
    raw = subprocess.run(['ffmpeg', '-v', 'error', '-i', film, '-vf', f'select=not(mod(n\\,{17000 // count})),scale={w}:{h}', '-fps_mode', 'passthrough',
                          '-frames:v', str(count), '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'], capture_output=True, check=True).stdout
    a = torch.frombuffer(bytearray(raw), dtype=torch.uint8).view(-1, h, w, 3).permute(0, 3, 1, 2)
    keep = a[:, :, ::16, ::16].float().std((1, 2, 3)) > 12  # black frames teach nothing
    return a[keep].contiguous()


def batch(frames, n, size):
    k = float(np.exp(np.random.uniform(np.log(1), np.log(3.5))))  # how much smaller the picture becomes
    s = min(int(size * k), 780)
    i = torch.randint(len(frames), (n,)).tolist()
    x = torch.stack([frames[j, :, y:y + s, z:z + s] for j, y, z in zip(i, np.random.randint(0, 800 - s, n), np.random.randint(0, 1920 - s, n))])
    x = x.to(D, non_blocking=True).float() / 255
    mode = np.random.choice(['area', 'bilinear', 'bicubic'])
    x = F.interpolate(x, (size, size), mode=mode, **({} if mode == 'area' else dict(align_corners=False, antialias=True)))
    if np.random.rand() < .5: x = x.flip(3)
    if np.random.rand() < .3: x = x.transpose(2, 3)
    if np.random.rand() < .3: x = x * torch.rand(n, 3, 1, 1, device=D).mul(.5).add(.7)
    if np.random.rand() < .5: x = x + torch.randn_like(x) * torch.rand(n, 1, 1, 1, device=D) * .04
    if np.random.rand() < .3:  # softness of a poor lens or of an enlarged clip
        d = np.random.uniform(1.2, 2)
        x = F.interpolate(F.interpolate(x, scale_factor=1 / d, mode='bilinear', antialias=True), (size, size), mode='bicubic', align_corners=False)
    if np.random.rand() < .4:  # blocks of a strongly packed film
        p = x[:, :, :size // 8 * 8, :size // 8 * 8].unfold(2, 8, 8).unfold(3, 8, 8)
        c = DCT @ p @ DCT.T
        q = QUANT * torch.rand(n, 1, 1, 1, 1, 1, device=D) * .25
        c = torch.round(c / (q + 1e-4)) * (q + 1e-4)
        x = (DCT.T @ c @ DCT).permute(0, 1, 2, 4, 3, 5).reshape(n, 3, size // 8 * 8, size // 8 * 8)
    return x.clamp(0, 1)


k = torch.arange(8).float()
DCT = (torch.cos((2 * k[None] + 1) * k[:, None] * np.pi / 16) * .5)
DCT[0] *= 2 ** -.5
DCT = DCT.to(D)
QUANT = ((k[None] + k[:, None]) / 14 * .9 + .1).to(D)

if __name__ == '__main__':
    a, b = dict(np.load(CLEAN)), dict(np.load(NOISY))
    teacher = Teacher(a, b, .3).to(D).half().eval()
    net = Student().to(D)
    print('parameters', sum(p.numel() for p in net.parameters()), flush=True)
    frames = load(FILM, 1600)
    print('pictures', tuple(frames.shape), flush=True)
    frames = frames.pin_memory()
    opt = torch.optim.Adam(net.parameters(), 1e-3, betas=(.9, .99))
    plan = torch.optim.lr_scheduler.OneCycleLR(opt, 1e-3, STEPS, pct_start=.03, final_div_factor=100)
    ema = {n: v.clone() for n, v in net.state_dict().items()}
    fft = lambda t: torch.view_as_real(torch.fft.rfft2(t.float(), norm='ortho'))
    start, seen = time.time(), 0
    for step in range(1, STEPS + 1):
        x = batch(frames, 24, 96)
        with torch.no_grad():
            y = F.avg_pool2d(teacher(x.half()).float().clamp(0, 1), 2)
        with torch.autocast('cuda', dtype=torch.bfloat16):
            z = net(x)
        loss = F.l1_loss(z.float(), y) + .05 * F.l1_loss(fft(z), fft(y))
        opt.zero_grad(set_to_none=True); loss.backward()
        nn.utils.clip_grad_norm_(net.parameters(), .5)
        opt.step(); plan.step(); seen += loss.item() if step % 50 == 0 else 0
        with torch.no_grad():
            m = min(.999, step / (step + 100))
            for n, v in net.state_dict().items(): ema[n].lerp_(v, 1 - m)
        if step % 2000 == 0:
            plain = F.interpolate(x, scale_factor=2, mode='bicubic', align_corners=False).clamp(0, 1)
            db = lambda t: -10 * torch.log10(F.mse_loss(t.float().clamp(0, 1), y)).item()
            print(f'{step} loss {seen / 40:.5f} net {db(z):.2f} dB, bicubic {db(plain):.2f} dB, {time.time() - start:.0f} s', flush=True)
            seen = 0
            np.savez(OUT + '.tmp.npz', **{n: v.cpu().numpy() for n, v in ema.items()}); os.replace(OUT + '.tmp.npz', OUT + '.npz')
