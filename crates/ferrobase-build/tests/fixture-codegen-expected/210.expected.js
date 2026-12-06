'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps, ColorValue } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
type FinishTransitioningEvent = Readonly<{}>;
export interface NativeProps extends ViewProps {
  nativeContainerBackgroundColor?: ColorValue | undefined;
  onFinishTransitioning?: CT.DirectEventHandler<FinishTransitioningEvent> | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSScreenStack';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScreenStack",
  directEventTypes: {
    topFinishTransitioning: {
      registrationName: "onFinishTransitioning"
    }
  },
  validAttributes: {
    nativeContainerBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    ...ConditionallyIgnoredEventHandlers({
      onFinishTransitioning: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
