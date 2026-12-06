'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
type GenericEmptyEvent = Readonly<{}>;
type OnDismissEventPayload = Readonly<{
  isNativeDismiss: boolean;
}>;
type ActivityMode = 'detached' | 'attached';
export interface NativeProps extends ViewProps {
  // Control

  // Codegen does not currently support non-optional enum.
  activityMode?: CT.WithDefault<ActivityMode, 'detached'>;
  screenKey: string;

  // Events

  onWillAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onWillDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDismiss?: CT.DirectEventHandler<OnDismissEventPayload> | undefined;
  onNativeDismissPrevented?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;

  // Configuration

  preventNativeDismiss?: CT.WithDefault<boolean, false>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSStackScreen';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSStackScreen",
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
    topNativeDismissPrevented: {
      registrationName: "onNativeDismissPrevented"
    }
  },
  validAttributes: {
    activityMode: true,
    screenKey: true,
    preventNativeDismiss: true,
    ...ConditionallyIgnoredEventHandlers({
      onWillAppear: true,
      onDidAppear: true,
      onWillDisappear: true,
      onDidDisappear: true,
      onDismiss: true,
      onNativeDismissPrevented: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
