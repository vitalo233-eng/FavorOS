// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_SPRING_H_
#define FAVOR_BROWSER_UI_SPRING_H_

#include "base/functional/callback.h"
#include "ui/gfx/animation/linear_animation.h"
#include "ui/views/animation/animation_delegate_views.h"

namespace favor {

// One number that follows a finger or springs to its place. A new target takes
// over from where the number is, so a movement can be caught half way. With
// animations switched off in the system it jumps.
class Spring : public views::AnimationDelegateViews {
 public:
  using Step = base::RepeatingCallback<void(float)>;

  Spring(views::View* view, float value, Step step);
  ~Spring() override;

  float value() const { return value_; }
  float target() const { return to_; }
  bool moving() const { return animation_.is_animating(); }

  void Set(float value);
  // `done` runs only if nothing takes over on the way.
  void To(float target,
          float velocity = 0,
          base::OnceClosure done = base::OnceClosure());

  // views::AnimationDelegateViews:
  void AnimationProgressed(const gfx::Animation* animation) override;
  void AnimationEnded(const gfx::Animation* animation) override;

 private:
  gfx::LinearAnimation animation_;
  float value_;
  float from_;
  float to_;
  float velocity_ = 0;
  Step step_;
  base::OnceClosure done_;
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_SPRING_H_
