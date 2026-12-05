'use client';

import type { CodegenTypes as CT, ColorValue, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
type GenericEmptyEvent = Readonly<{}>;
type DetentChangedEvent = Readonly<{
  index: CT.Int32;
}>;
interface NativeProps extends ViewProps {
  // General
  isOpen?: CT.WithDefault<boolean, false>;
  detents?: CT.Double[] | undefined;
  prefersGrabberVisible?: CT.WithDefault<boolean, false>;
  preferredCornerRadius?: CT.WithDefault<CT.Float, -1.0>;
  largestUndimmedDetentIndex?: CT.WithDefault<CT.Int32, -1>;
  initialDetentIndex?: CT.WithDefault<CT.Int32, 0>;
  prefersScrollingExpandsWhenScrolledToEdge?: CT.WithDefault<boolean, true>;
  preventNativeDismiss?: CT.WithDefault<boolean, false>;
  nativeContainerBackgroundColor?: ColorValue | undefined;
  // Events
  onWillAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onWillDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDismiss?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onNativeDismiss?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onNativeDismissPrevented?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDetentChanged?: CT.DirectEventHandler<DetentChangedEvent> | undefined;

  // Workaround helper that triggers a synchronous event to flush a pending
  // shadow-node state update in the current event beat. Mirrors iOS's
  // `EventQueue::UpdateMode::unstable_Immediate`, which Android does not expose
  // to Java/Kotlin as of now.
  // TODO: Remove when a synchronous state update API is exposed on Android.
  // https://github.com/facebook/react-native/pull/56311
  onSyncFlush?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSFormSheetHost';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSFormSheetHost",
  directEventTypes: {
    topWillAppear: {
      registrationName: "onWillAppear"
    },
    topDidAppear: {
      registrationName: "onDidAppear"
    },
    topWillDisappear: {
      registrationName: "onWillDisappear"
    },
    topDidDisappear: {
      registrationName: "onDidDisappear"
    },
    topDismiss: {
      registrationName: "onDismiss"
    },
    topNativeDismiss: {
      registrationName: "onNativeDismiss"
    },
    topNativeDismissPrevented: {
      registrationName: "onNativeDismissPrevented"
    },
    topDetentChanged: {
      registrationName: "onDetentChanged"
    },
    topSyncFlush: {
      registrationName: "onSyncFlush"
    }
  },
  validAttributes: {
    isOpen: true,
    detents: true,
    prefersGrabberVisible: true,
    preferredCornerRadius: true,
    largestUndimmedDetentIndex: true,
    initialDetentIndex: true,
    prefersScrollingExpandsWhenScrolledToEdge: true,
    preventNativeDismiss: true,
    nativeContainerBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    ...ConditionallyIgnoredEventHandlers({
      onWillAppear: true,
      onDidAppear: true,
      onWillDisappear: true,
      onDidDisappear: true,
      onDismiss: true,
      onNativeDismiss: true,
      onNativeDismissPrevented: true,
      onDetentChanged: true,
      onSyncFlush: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
