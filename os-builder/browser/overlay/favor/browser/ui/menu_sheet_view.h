// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_UI_MENU_SHEET_VIEW_H_
#define FAVOR_BROWSER_UI_MENU_SHEET_VIEW_H_

#include <vector>

#include "base/functional/callback.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "favor/browser/ui/spring.h"
#include "ui/base/metadata/metadata_header_macros.h"
#include "ui/events/event_handler.h"
#include "ui/views/view.h"

class BrowserWindowInterface;

namespace gfx {
struct VectorIcon;
}

namespace views {
class Label;
class ScrollView;
}  // namespace views

namespace favor {

// The menu of the phone: a sheet that comes up from the lower edge and follows
// the finger down again.
class MenuSheetView : public views::View {
  METADATA_HEADER(MenuSheetView, views::View)

 public:
  MenuSheetView(BrowserWindowInterface* browser,
                base::RepeatingClosure closed);
  ~MenuSheetView() override;

  bool open() const { return open_; }
  void Open();
  void Close();
  void Dismiss();

  // views::View:
  void Layout(PassKey) override;
  bool OnMousePressed(const ui::MouseEvent& event) override;
  void OnGestureEvent(ui::GestureEvent* event) override;
  bool AcceleratorPressed(const ui::Accelerator& accelerator) override;
  void OnThemeChanged() override;

  views::View* panel_for_testing() { return panel_; }

 private:
  // Sees the gestures of the panel before its rows: pulling the sheet down.
  class PullHandler : public ui::EventHandler {
   public:
    explicit PullHandler(MenuSheetView* sheet) : sheet_(sheet) {}
    void OnGestureEvent(ui::GestureEvent* event) override;

   private:
    const raw_ptr<MenuSheetView> sheet_;
  };

  void Fill();
  void AddRow(const gfx::VectorIcon& icon,
              const std::u16string& text,
              base::RepeatingClosure action);
  void AddCommand(const gfx::VectorIcon& icon, int text, int command);
  void Run(base::RepeatingClosure action);
  void Zoom(int command);
  void ShowZoom();
  void OnPanelGesture(ui::GestureEvent* event);
  void Progress(float value);
  void Finish();
  int PanelHeight() const;

  const raw_ptr<BrowserWindowInterface> browser_;
  base::RepeatingClosure closed_;
  raw_ptr<views::View> shade_ = nullptr;
  raw_ptr<views::View> panel_ = nullptr;
  raw_ptr<views::ScrollView> scroll_ = nullptr;
  raw_ptr<views::View> rows_ = nullptr;
  raw_ptr<views::Label> zoom_ = nullptr;
  bool open_ = false;
  bool pulling_ = false;
  Spring progress_;
  PullHandler pull_{this};
  base::WeakPtrFactory<MenuSheetView> weak_factory_{this};
};

}  // namespace favor

#endif  // FAVOR_BROWSER_UI_MENU_SHEET_VIEW_H_
