// Runs the network that tells whose face it is (crates/favor-face/src/fast.rs) with ncnn, on the processor. A video card
// is quicker at one face, but needs seconds to take the network in, and a look at the lock screen is shorter than that.
#include <cstring>
#include <net.h>

extern "C" {

void *facenet_load(const char *param, const char *bin, int threads)
{
    auto *net = new ncnn::Net;
    net->opt.use_vulkan_compute = false;
    // Newer ARM processors would count in half precision: quicker, but the answers move, and the limit that keeps a
    // stranger out was measured with exact ones.
    net->opt.use_fp16_packed = net->opt.use_fp16_storage = net->opt.use_fp16_arithmetic = net->opt.use_bf16_storage = false;
    // Getting the weights ready for this one takes as long as reading a whole face, and a look reads only a few. The
    // answers are the same without it.
    net->opt.use_winograd43_convolution = false;
    net->opt.num_threads = threads > 0 ? threads : 1;
    if (net->load_param(param) == 0 && net->load_model(bin) == 0) return net;
    delete net;
    return nullptr;
}

/// in: three planes of 112x112; out: `n` numbers. 0 when it worked.
int facenet_read(void *net, const float *in, float *out, int n)
{
    ncnn::Mat m(112, 112, 3), r;
    if (m.empty()) return -1;
    for (int p = 0; p < 3; ++p) memcpy(m.channel(p), in + p * 112 * 112, 112 * 112 * sizeof(float));
    auto e = static_cast<ncnn::Net *>(net)->create_extractor();
    if (e.input("in", m) != 0 || e.extract("out", r) != 0 || r.dims != 1 || r.w != n || r.elemsize != sizeof(float)) return -1;
    memcpy(out, r, n * sizeof(float));
    return 0;
}

void facenet_free(void *net) { delete static_cast<ncnn::Net *>(net); }
}
