'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps, ColorValue } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
type ScreenEvent = Readonly<{}>;
type ScreenDismissedEvent = Readonly<{
  dismissCount: CT.Int32;
}>;
type TransitionProgressEvent = Readonly<{
  progress: CT.Double;
  closing: CT.Int32;
  goingForward: CT.Int32;
}>;
type HeaderHeightChangeEvent = Readonly<{
  headerHeight: CT.Double;
}>;
type SheetDetentChangedEvent = Readonly<{
  index: CT.Int32;
  isStable: boolean;
}>;
type GestureResponseDistanceType = Readonly<{
  start: CT.Float;
  end: CT.Float;
  top: CT.Float;
  bottom: CT.Float;
}>;
type StackPresentation = 'push' | 'modal' | 'transparentModal' | 'fullScreenModal' | 'formSheet' | 'pageSheet' | 'containedModal' | 'containedTransparentModal';
type StackAnimation = 'default' | 'flip' | 'simple_push' | 'none' | 'fade' | 'slide_from_right' | 'slide_from_left' | 'slide_from_bottom' | 'fade_from_bottom' | 'ios_from_right' | 'ios_from_left';
type SwipeDirection = 'vertical' | 'horizontal';
type ReplaceAnimation = 'pop' | 'push';
type ScrollEdgeEffect = 'automatic' | 'hard' | 'soft' | 'hidden';
type OptionalBoolean = 'undefined' | 'false' | 'true';
export interface NativeProps extends ViewProps {
  onAppear?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onDisappear?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onDismissed?: CT.DirectEventHandler<ScreenDismissedEvent> | undefined;
  onNativeDismissCancelled?: CT.DirectEventHandler<ScreenDismissedEvent> | undefined;
  onWillAppear?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onWillDisappear?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onHeaderHeightChange?: CT.DirectEventHandler<HeaderHeightChangeEvent> | undefined;
  onTransitionProgress?: CT.DirectEventHandler<TransitionProgressEvent> | undefined;
  onGestureCancel?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onHeaderBackButtonClicked?: CT.DirectEventHandler<ScreenEvent> | undefined;
  onSheetDetentChanged?: CT.DirectEventHandler<SheetDetentChangedEvent> | undefined;
  screenId?: CT.WithDefault<string, ''>;
  sheetAllowedDetents?: number[] | undefined;
  sheetLargestUndimmedDetent?: CT.WithDefault<CT.Int32, -1>;
  sheetGrabberVisible?: CT.WithDefault<boolean, false>;
  sheetCornerRadius?: CT.WithDefault<CT.Float, -1.0>;
  sheetExpandsWhenScrolledToEdge?: CT.WithDefault<boolean, false>;
  sheetInitialDetent?: CT.WithDefault<CT.Int32, 0>;
  sheetElevation?: CT.WithDefault<CT.Int32, 24>;
  sheetShouldOverflowTopInset?: CT.WithDefault<boolean, false>;
  sheetDefaultResizeAnimationEnabled?: CT.WithDefault<boolean, true>;
  customAnimationOnSwipe?: boolean | undefined;
  fullScreenSwipeEnabled?: CT.WithDefault<OptionalBoolean, 'undefined'>;
  fullScreenSwipeShadowEnabled?: CT.WithDefault<boolean, true>;
  homeIndicatorHidden?: boolean | undefined;
  preventNativeDismiss?: boolean | undefined;
  gestureEnabled?: CT.WithDefault<boolean, true>;
  statusBarColor?: ColorValue | undefined;
  statusBarHidden?: boolean | undefined;
  screenOrientation?: string | undefined;
  statusBarAnimation?: string | undefined;
  statusBarStyle?: string | undefined;
  statusBarTranslucent?: boolean | undefined;
  gestureResponseDistance?: GestureResponseDistanceType | undefined;
  stackPresentation?: CT.WithDefault<StackPresentation, 'push'>;
  stackAnimation?: CT.WithDefault<StackAnimation, 'default'>;
  transitionDuration?: CT.WithDefault<CT.Int32, 500>;
  replaceAnimation?: CT.WithDefault<ReplaceAnimation, 'pop'>;
  swipeDirection?: CT.WithDefault<SwipeDirection, 'horizontal'>;
  hideKeyboardOnSwipe?: boolean | undefined;
  activityState?: CT.WithDefault<CT.Float, -1.0>;
  navigationBarColor?: ColorValue | undefined;
  navigationBarTranslucent?: boolean | undefined;
  navigationBarHidden?: boolean | undefined;
  nativeBackButtonDismissalEnabled?: boolean | undefined;
  bottomScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  leftScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  rightScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  topScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  synchronousShadowStateUpdatesEnabled?: CT.WithDefault<boolean, true>;
  androidResetScreenShadowStateOnOrientationChangeEnabled?: CT.WithDefault<boolean, true>;
  iosOrientationInheritanceFixEnabled?: CT.WithDefault<boolean, true>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSScreen';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScreen",
  directEventTypes: {
    topAppear: {
      registrationName: "onAppear"
    },
    topDisappear: {
      registrationName: "onDisappear"
    },
    topDismissed: {
      registrationName: "onDismissed"
    },
    topNativeDismissCancelled: {
      registrationName: "onNativeDismissCancelled"
    },
    topWillAppear: {
      registrationName: "onWillAppear"
    },
    topWillDisappear: {
      registrationName: "onWillDisappear"
    },
    topHeaderHeightChange: {
      registrationName: "onHeaderHeightChange"
    },
    topTransitionProgress: {
      registrationName: "onTransitionProgress"
    },
    topGestureCancel: {
      registrationName: "onGestureCancel"
    },
    topHeaderBackButtonClicked: {
      registrationName: "onHeaderBackButtonClicked"
    },
    topSheetDetentChanged: {
      registrationName: "onSheetDetentChanged"
    }
  },
  validAttributes: {
    screenId: true,
    sheetAllowedDetents: true,
    sheetLargestUndimmedDetent: true,
    sheetGrabberVisible: true,
    sheetCornerRadius: true,
    sheetExpandsWhenScrolledToEdge: true,
    sheetInitialDetent: true,
    sheetElevation: true,
    sheetShouldOverflowTopInset: true,
    sheetDefaultResizeAnimationEnabled: true,
    customAnimationOnSwipe: true,
    fullScreenSwipeEnabled: true,
    fullScreenSwipeShadowEnabled: true,
    homeIndicatorHidden: true,
    preventNativeDismiss: true,
    gestureEnabled: true,
    statusBarColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    statusBarHidden: true,
    screenOrientation: true,
    statusBarAnimation: true,
    statusBarStyle: true,
    statusBarTranslucent: true,
    gestureResponseDistance: true,
    stackPresentation: true,
    stackAnimation: true,
    transitionDuration: true,
    replaceAnimation: true,
    swipeDirection: true,
    hideKeyboardOnSwipe: true,
    activityState: true,
    navigationBarColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    navigationBarTranslucent: true,
    navigationBarHidden: true,
    nativeBackButtonDismissalEnabled: true,
    bottomScrollEdgeEffect: true,
    leftScrollEdgeEffect: true,
    rightScrollEdgeEffect: true,
    topScrollEdgeEffect: true,
    synchronousShadowStateUpdatesEnabled: true,
    androidResetScreenShadowStateOnOrientationChangeEnabled: true,
    iosOrientationInheritanceFixEnabled: true,
    ...ConditionallyIgnoredEventHandlers({
      onAppear: true,
      onDisappear: true,
      onDismissed: true,
      onNativeDismissCancelled: true,
      onWillAppear: true,
      onWillDisappear: true,
      onHeaderHeightChange: true,
      onTransitionProgress: true,
      onGestureCancel: true,
      onHeaderBackButtonClicked: true,
      onSheetDetentChanged: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
