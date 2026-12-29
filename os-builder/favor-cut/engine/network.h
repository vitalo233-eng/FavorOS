// What every network needs on a card: loading, programs of our own, memory. Only for the engine itself.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "neural.h"
#include "pool.h"
#include <algorithm>
#include <cmath>
#include <cstring>
#include <fstream>
#include <memory>
#include <mutex>
#include <string>
#include <vector>
#include <command.h>
#include <datareader.h>
#include <gpu.h>
#include <layer.h>
#include <net.h>
#include <pipeline.h>

namespace favor {

inline std::string readFile(const std::string &name)
{
    std::ifstream f(modelFolder() + "/" + name, std::ios::binary);
    return std::string(std::istreambuf_iterator<char>(f), {});
}

inline ncnn::Mat area(int w, int h, int c = 1)
{
    ncnn::Mat m;
    m.w = w;
    m.h = h;
    m.c = c;
    return m;
}

inline ncnn::vk_constant_type num(int v)
{
    ncnn::vk_constant_type c;
    c.i = v;
    return c;
}
inline ncnn::vk_constant_type num(float v)
{
    ncnn::vk_constant_type c;
    c.f = v;
    return c;
}

inline std::unique_ptr<ncnn::Pipeline> pipeline(const ncnn::VulkanDevice *dev, const char *code, const ncnn::Option &opt)
{
    std::vector<uint32_t> spirv;
    if (ncnn::compile_spirv_module(code, int(strlen(code)), opt, spirv) != 0) return {};
    auto p = std::make_unique<ncnn::Pipeline>(dev);
    p->set_optimal_local_size_xyz(8, 8, 1);
    if (p->create(spirv.data(), spirv.size() * 4, {}) != 0) return {};
    return p;
}

/// A network on one card, with the programs that bring pictures in and out.
struct Loaded {
    ncnn::Net net;
    std::unique_ptr<ncnn::Pipeline> load, store, fill, lead;
    int scale = 1;
    std::vector<unsigned char> weights; // the network may point into it
};

inline void setup(Loaded &m, const Gpu &gpu)
{
    m.net.opt.use_vulkan_compute = true;
    m.net.opt.num_threads = 1;
    m.net.opt.use_fp16_packed = m.net.opt.use_fp16_storage = m.net.opt.use_fp16_arithmetic = true;
    m.net.set_vulkan_device(gpu.index);
}

struct Memory {
    explicit Memory(const Gpu &gpu, const ncnn::Option &base)
        : dev(gpu.device), blob(dev->acquire_blob_allocator()), staging(dev->acquire_staging_allocator()), opt(base)
    {
        opt.blob_vkallocator = opt.workspace_vkallocator = blob;
        opt.staging_vkallocator = staging;
    }
    ~Memory()
    {
        dev->reclaim_blob_allocator(blob);
        dev->reclaim_staging_allocator(staging);
    }
    const ncnn::VulkanDevice *dev;
    ncnn::VkAllocator *blob, *staging;
    ncnn::Option opt;
};

inline ncnn::Mat pixels(const uint8_t *data, int w, int h)
{
    return ncnn::Mat(w * h, const_cast<uint8_t *>(data), size_t(4), 1);
}

inline ncnn::VkMat planes(int w, int h, int c, const ncnn::Option &opt)
{
    ncnn::VkMat m;
    m.create(w, h, c, opt.use_fp16_storage || opt.use_fp16_packed ? 2u : 4u, 1, opt.blob_vkallocator);
    return m;
}

/// Planes one after another, whatever way the card has packed them.
inline ncnn::VkMat flat(const Gpu &gpu, const ncnn::VkMat &m, ncnn::VkCompute &cmd, const ncnn::Option &opt)
{
    if (m.elempack == 1) return m;
    ncnn::VkMat f;
    gpu.device->convert_packing(m, f, 1, cmd, opt);
    return f;
}

} // namespace favor
