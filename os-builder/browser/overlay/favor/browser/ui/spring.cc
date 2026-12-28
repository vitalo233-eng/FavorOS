// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/ui/spring.h"

#include <utility>

#include "base/time/time.h"
#include "favor/common/spring_curve.h"
#include "ui/gfx/animation/animation.h"

namespace favor {

Spring::Spring(views::View* view, float value, Step step)
    : AnimationDelegateViews(view),
      animation_(base::Seconds(kSpringSeconds),
                 gfx::LinearAnimation::kDefaultFrameRate,
                 this),
      value_(value),
      from_(value),
      to_(value),
      step_(std::move(step)) {}

Spring::~Spring() = default;

void Spring::Set(float value) {
  done_.Reset();
  to_ = value;
  animation_.Stop();
  value_ = value;
  step_.Run(value_);
}

void Spring::To(float target, float velocity, base::OnceClosure done) {
  // Stopping tells the delegate; what the old movement promised is dropped.
  done_.Reset();
  animation_.Stop();
  from_ = value_;
  to_ = target;
  velocity_ = velocity;
  done_ = std::move(done);
  if ((from_ == to_ && velocity == 0) ||
      !gfx::Animation::ShouldRenderRichAnimation()) {
    value_ = to_;
    step_.Run(value_);
    if (done_) {
      std::move(done_).Run();
    }
    return;
  }
  animation_.Start();
}

void Spring::AnimationProgressed(const gfx::Animation* animation) {
  value_ = SpringAt(from_, to_, velocity_,
                    animation->GetCurrentValue() * kSpringSeconds);
  step_.Run(value_);
}

void Spring::AnimationEnded(const gfx::Animation* animation) {
  if (animation->GetCurrentValue() < 1.0) {
    return;
  }
  value_ = to_;
  step_.Run(value_);
  if (done_) {
    std::move(done_).Run();
  }
}

}  // namespace favor
