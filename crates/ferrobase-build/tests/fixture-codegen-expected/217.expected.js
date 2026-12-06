'use client';

import type { CodegenTypes as CT, HostComponent, ViewProps } from 'react-native';
import { codegenNativeComponent } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
type GenericEmptyEvent = Readonly<{}>;
type SplitScreenColumnType = 'column' | 'inspector';
interface NativeProps extends ViewProps {
  // Config
  columnType?: CT.WithDefault<SplitScreenColumnType, 'column'>;

  // Events
  onWillAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidAppear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onWillDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
  onDidDisappear?: CT.DirectEventHandler<GenericEmptyEvent> | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSSplitScreen';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSSplitScreen",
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
    }
  },
  validAttributes: {
    columnType: true,
    ...ConditionallyIgnoredEventHandlers({
      onWillAppear: true,
      onDidAppear: true,
      onWillDisappear: true,
      onDidDisappear: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
