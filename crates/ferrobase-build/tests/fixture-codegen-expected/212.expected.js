'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';
type ScrollEdgeEffect = 'automatic' | 'hard' | 'soft' | 'hidden';
interface NativeProps extends ViewProps {
  leftScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  topScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  rightScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
  bottomScrollEdgeEffect?: CT.WithDefault<ScrollEdgeEffect, 'automatic'>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RNSScrollViewMarker';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScrollViewMarker",
  validAttributes: {
    leftScrollEdgeEffect: true,
    topScrollEdgeEffect: true,
    rightScrollEdgeEffect: true,
    bottomScrollEdgeEffect: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
